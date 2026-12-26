// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use kylver_luau::ViewNode;
use kylver_services::ShellSnapshot;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverflowActionKind {
    OpenPanel,
    ToggleStayAwake,
    StopRecording,
    ReadOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverflowItem {
    pub id: String,
    pub label: String,
    pub detail: Option<String>,
    pub action: OverflowActionKind,
}

#[derive(Clone, Debug, Default)]
pub struct BarOverflowRegistry {
    entries: Arc<Mutex<HashMap<String, Vec<OverflowItem>>>>,
}

impl BarOverflowRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_items(&self, monitor: &str, items: Vec<OverflowItem>) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if items.is_empty() {
            guard.remove(monitor);
        } else {
            guard.insert(monitor.to_owned(), items);
        }
    }

    #[must_use]
    pub fn items(&self, monitor: &str) -> Vec<OverflowItem> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(monitor)
            .cloned()
            .unwrap_or_default()
    }
}

#[must_use]
pub fn overflow_item_from_node(
    ext_id: &str,
    node: &ViewNode,
    snapshot: &ShellSnapshot,
) -> OverflowItem {
    OverflowItem {
        id: ext_id.to_owned(),
        label: widget_display_name(ext_id),
        detail: summarize_widget(ext_id, node, snapshot),
        action: widget_action_kind(ext_id, snapshot),
    }
}

fn widget_display_name(ext_id: &str) -> String {
    match ext_id {
        "kylver.perf" => "Performance".to_owned(),
        "kylver.media" => "Media".to_owned(),
        "kylver.capture" => "Capture".to_owned(),
        "kylver.indicators" => "Indicators".to_owned(),
        "kylver.stay-awake" => "Stay Awake".to_owned(),
        "kylver.tray" => "System Tray".to_owned(),
        "kylver.keyboard-layout" => "Keyboard Layout".to_owned(),
        "kylver.bluetooth" => "Bluetooth".to_owned(),
        "kylver.audio" => "Audio".to_owned(),
        "kylver.network" => "Network".to_owned(),
        "kylver.notifications" => "Notifications".to_owned(),
        "kylver.power" => "Power".to_owned(),
        "kylver.monitor" => "Display".to_owned(),
        other => other
            .strip_prefix("kylver.")
            .unwrap_or(other)
            .replace(['-', '_'], " "),
    }
}

fn widget_action_kind(ext_id: &str, snapshot: &ShellSnapshot) -> OverflowActionKind {
    match ext_id {
        "kylver.perf" | "kylver.indicators" => OverflowActionKind::ReadOnly,
        "kylver.stay-awake" => OverflowActionKind::ToggleStayAwake,
        "kylver.capture" if snapshot.capture.status.recording => OverflowActionKind::StopRecording,
        _ => OverflowActionKind::OpenPanel,
    }
}

fn summarize_widget(ext_id: &str, node: &ViewNode, snapshot: &ShellSnapshot) -> Option<String> {
    match ext_id {
        "kylver.perf" => {
            let raw = snapshot.compositor.raw();
            let cpu = raw.compositor_cpu_tenths;
            Some(format!(
                "{} FPS · CPU {}.{}%",
                raw.compositor_fps,
                cpu / 10,
                cpu % 10
            ))
        }
        "kylver.media" => summarize_media(snapshot),
        "kylver.capture" if snapshot.capture.status.recording => {
            let secs = snapshot.capture.status.elapsed_ms / 1000;
            Some(format!("REC {:02}:{:02}", secs / 60, secs % 60))
        }
        "kylver.stay-awake" => Some(
            if snapshot.idle.stay_awake {
                "On"
            } else {
                "Off"
            }
            .to_owned(),
        ),
        "kylver.notifications" => {
            let count = snapshot.notifications.unread_count;
            (count > 0).then(|| count.to_string())
        }
        "kylver.power" => snapshot
            .power
            .battery
            .is_present
            .then(|| format!("{}%", snapshot.power.battery.percentage.round() as i32)),
        "kylver.indicators" => summarize_indicators(snapshot),
        "kylver.tray" => {
            let count = snapshot.tray.items.len();
            (count > 0).then(|| format!("{count} items"))
        }
        "kylver.keyboard-layout" => {
            let code = snapshot
                .compositor
                .raw()
                .input
                .keyboard
                .active_short_code
                .trim();
            (!code.is_empty()).then(|| code.to_owned())
        }
        _ => first_text(node).filter(|s| !s.trim().is_empty()),
    }
}

fn summarize_media(snapshot: &ShellSnapshot) -> Option<String> {
    let player = snapshot.media.active.as_ref()?;
    let title = player.title.trim();
    Some(if title.is_empty() {
        player.identity.clone()
    } else {
        title.to_owned()
    })
}

fn summarize_indicators(snapshot: &ShellSnapshot) -> Option<String> {
    let comp = snapshot.compositor.raw();
    let mut active = Vec::new();
    if snapshot.capture.status.recording {
        active.push("Rec");
    }
    if comp.keyboard_locks.caps_lock {
        active.push("Caps");
    }
    if comp.night_light.as_ref().is_some_and(|nl| nl.active) {
        active.push("Night");
    }
    if snapshot.notifications.dnd {
        active.push("DND");
    }
    (!active.is_empty()).then(|| active.join(" · "))
}

fn first_text(node: &ViewNode) -> Option<String> {
    match node {
        ViewNode::Text { text, .. } | ViewNode::Marquee { text, .. } => Some(text.clone()),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Box { children, .. }
        | ViewNode::Stack { children, .. } => children.iter().find_map(first_text),
        _ => None,
    }
}
