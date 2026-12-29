// SPDX-License-Identifier: MIT

use kylver_luau::ViewNode;
use kylver_services::ShellSnapshot;

use super::{OverflowActionKind, OverflowItem};

#[derive(Clone, Copy, Debug)]
pub struct OverflowItemContext<'a> {
    pub snapshot: &'a ShellSnapshot,
    pub monitor_name: &'a str,
}

#[must_use]
pub fn overflow_item_from_node(
    ext_id: &str,
    node: &ViewNode,
    ctx: OverflowItemContext<'_>,
) -> OverflowItem {
    OverflowItem {
        id: ext_id.to_owned(),
        label: widget_display_name(ext_id),
        detail: summarize_widget(ext_id, node, ctx),
        action: widget_action_kind(ext_id, ctx.snapshot),
    }
}

fn widget_display_name(ext_id: &str) -> String {
    match ext_id {
        "kylver.perf" => "Performance".to_owned(),
        "kylver.media" => "Media".to_owned(),
        "kylver.capture" => "Capture".to_owned(),
        "kylver.indicators" => "Indicators".to_owned(),
        "kylver.stay-awake" => "Stay Awake".to_owned(),
        "kylver.tray" => "System tray".to_owned(),
        "kylver.keyboard-layout" => "Keyboard layout".to_owned(),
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

fn summarize_widget(ext_id: &str, node: &ViewNode, ctx: OverflowItemContext<'_>) -> Option<String> {
    let snapshot = ctx.snapshot;
    match ext_id {
        "kylver.perf" => {
            let raw = snapshot.compositor.raw();
            let fps = raw
                .outputs
                .iter()
                .find(|o| o.name == ctx.monitor_name)
                .and_then(|o| o.fps)
                .unwrap_or(raw.compositor_fps);
            let cpu = raw.compositor_cpu_tenths;
            Some(format!("{fps} FPS · CPU {}.{}%", cpu / 10, cpu % 10))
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
        "kylver.bluetooth" => summarize_bluetooth(snapshot),
        "kylver.monitor" => summarize_monitor(snapshot),
        "kylver.keyboard-layout" => format_effective_input_method(snapshot)
            .or_else(|| first_text(node).filter(|s| !s.trim().is_empty())),
        _ => first_text(node).filter(|s| !s.trim().is_empty()),
    }
}

fn summarize_bluetooth(snapshot: &ShellSnapshot) -> Option<String> {
    if !snapshot.bluetooth.available {
        return None;
    }
    let connected = snapshot
        .bluetooth
        .devices
        .iter()
        .filter(|d| d.connected)
        .count();
    if connected > 0 {
        return Some(format!("{connected} connected"));
    }
    let powered = snapshot
        .bluetooth
        .default_adapter()
        .is_some_and(|a| a.powered);
    Some(if powered { "On" } else { "Off" }.to_owned())
}

fn summarize_monitor(snapshot: &ShellSnapshot) -> Option<String> {
    let comp = snapshot.compositor.raw();
    comp.outputs
        .iter()
        .find(|o| o.focused)
        .or_else(|| comp.outputs.first())
        .map(|o| o.name.clone())
        .filter(|n| !n.trim().is_empty())
}

struct ImeSpec<'a> {
    active: &'a str,
    short: &'a str,
}

impl<'a> ImeSpec<'a> {
    fn from_active(active: &'a str, short: &'a str) -> Self {
        Self {
            active: active.trim(),
            short: short.trim(),
        }
    }

    fn short_glyph(&self) -> &'a str {
        if !self.short.is_empty() {
            return self.short;
        }
        match self.active.to_ascii_lowercase().as_str() {
            "mozc" | "anthy" | "kkc" | "skk" => "あ",
            "hangul" => "한",
            "pinyin" | "libpinyin" | "rime" | "shuangpin" | "wubi" | "wbx" => "拼",
            "chewing" | "bopomofo" => "注",
            "cangjie5" | "cangjie" | "cangjie3" | "quick5" | "quick3" => "倉",
            _ => "",
        }
    }

    fn display_name(&self) -> String {
        match self.active.to_ascii_lowercase().as_str() {
            "mozc" => "Mozc".to_owned(),
            "anthy" => "Anthy".to_owned(),
            "kkc" => "KKC".to_owned(),
            "skk" => "SKK".to_owned(),
            "hangul" => "Hangul".to_owned(),
            "pinyin" | "libpinyin" => "Pinyin".to_owned(),
            "rime" => "Rime".to_owned(),
            "shuangpin" => "Shuangpin".to_owned(),
            "wubi" | "wbx" => "Wubi".to_owned(),
            "chewing" => "Chewing".to_owned(),
            "bopomofo" => "Bopomofo".to_owned(),
            "cangjie5" | "cangjie" | "cangjie3" => "Cangjie".to_owned(),
            "quick5" | "quick3" => "Quick".to_owned(),
            "" => String::new(),
            _ => {
                let mut chars = self.active.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().chain(chars).collect(),
                    None => String::new(),
                }
            }
        }
    }

    fn format(&self) -> Option<String> {
        let display = self.display_name();
        let short = self.short_glyph();
        match (display.as_str(), short) {
            ("", "") => None,
            (d, "") => Some(d.to_owned()),
            ("", s) => Some(s.to_owned()),
            (d, s) if d == s => Some(d.to_owned()),
            (d, s) => Some(format!("{d} {s}")),
        }
    }
}

fn format_effective_input_method(snapshot: &ShellSnapshot) -> Option<String> {
    let fcitx = &snapshot.fcitx5;
    if fcitx.available && fcitx.is_ime_active {
        let label = ImeSpec::from_active(&fcitx.active_im, &fcitx.short_label).format();
        if label.is_some() {
            return label;
        }
    }
    let code = snapshot
        .compositor
        .raw()
        .input
        .keyboard
        .active_short_code
        .trim();
    (!code.is_empty()).then(|| code.to_owned())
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
    let has_capture_widget = snapshot
        .config
        .bar
        .layout
        .as_ref()
        .is_none_or(|l| l.contains("kylver.capture").is_some());
    if snapshot.capture.status.recording && !has_capture_widget {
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::ipc::{KeyboardLockState, NightLightSnapshot, OutputSummary};
    use kylver_services::{
        BarLayoutConfig, BluetoothAdapter, BluetoothDevice, Fcitx5InputMethod, ServiceHub,
    };

    use super::*;

    #[test]
    fn effective_input_method_prefers_active_ime_over_xkb() {
        let mut snap = ServiceHub::offline().snapshot();
        let mut comp = snap.compositor.raw().clone();
        comp.input.keyboard.active_short_code = "DE".to_owned();
        snap.compositor = kylver_services::KylverCompositorSnapshot::from_protocol(comp);
        snap.fcitx5.available = true;
        snap.fcitx5.active_im = "mozc".to_owned();
        snap.fcitx5.short_label = "あ".to_owned();
        snap.fcitx5.is_ime_active = true;
        snap.fcitx5.input_methods = vec![Fcitx5InputMethod {
            name: "mozc".to_owned(),
            layout: String::new(),
            short_label: "あ".to_owned(),
            is_keyboard: false,
        }];
        assert_eq!(
            format_effective_input_method(&snap).as_deref(),
            Some("Mozc あ")
        );

        snap.fcitx5.is_ime_active = false;
        assert_eq!(format_effective_input_method(&snap).as_deref(), Some("DE"));

        snap.fcitx5.is_ime_active = true;
        snap.fcitx5.short_label.clear();
        assert_eq!(
            format_effective_input_method(&snap).as_deref(),
            Some("Mozc あ")
        );

        snap.fcitx5.active_im = "hangul".to_owned();
        assert_eq!(
            format_effective_input_method(&snap).as_deref(),
            Some("Hangul 한")
        );

        snap.fcitx5.active_im = "chewing".to_owned();
        assert_eq!(
            format_effective_input_method(&snap).as_deref(),
            Some("Chewing 注")
        );

        snap.fcitx5.active_im = "customim".to_owned();
        assert_eq!(
            format_effective_input_method(&snap).as_deref(),
            Some("Customim")
        );
    }

    #[test]
    fn indicators_summary_omits_duplicate_rec_when_capture_widget_is_present() {
        let mut snap = ServiceHub::offline().snapshot();
        snap.capture.status.recording = true;
        Arc::make_mut(&mut snap.notifications).dnd = true;
        let mut comp = snap.compositor.raw().clone();
        comp.keyboard_locks = KeyboardLockState {
            caps_lock: true,
            num_lock: false,
        };
        comp.night_light = Some(NightLightSnapshot {
            active: true,
            ..NightLightSnapshot::default()
        });
        comp.outputs = vec![OutputSummary {
            name: "DP-1".to_owned(),
            focused: true,
            ..OutputSummary::default()
        }];
        snap.compositor = kylver_services::KylverCompositorSnapshot::from_protocol(comp);
        snap.config.bar.layout = Some(BarLayoutConfig::default_bundled());
        assert_eq!(
            summarize_indicators(&snap).as_deref(),
            Some("Caps · Night · DND")
        );

        snap.config.bar.layout = Some(BarLayoutConfig {
            center_end: vec!["kylver.indicators".to_owned()],
            ..BarLayoutConfig::default()
        });
        assert_eq!(
            summarize_indicators(&snap).as_deref(),
            Some("Rec · Caps · Night · DND")
        );

        assert_eq!(summarize_monitor(&snap).as_deref(), Some("DP-1"));
        snap.bluetooth.available = true;
        snap.bluetooth.adapters = vec![BluetoothAdapter {
            path: "/org/bluez/hci0".to_owned(),
            alias: "hci0".to_owned(),
            powered: true,
            discovering: false,
            discoverable: false,
        }];
        snap.bluetooth.devices = vec![
            BluetoothDevice {
                connected: true,
                ..BluetoothDevice::default()
            },
            BluetoothDevice {
                connected: true,
                ..BluetoothDevice::default()
            },
        ];
        assert_eq!(summarize_bluetooth(&snap).as_deref(), Some("2 connected"));
    }

    fn output_with_fps(name: &str, fps: Option<u32>) -> OutputSummary {
        OutputSummary {
            name: name.to_owned(),
            fps,
            ..OutputSummary::default()
        }
    }

    #[test]
    fn perf_overflow_summary_uses_per_output_fps_and_shared_cpu() {
        let mut snap = ServiceHub::offline().snapshot();
        let comp = kylver_protocol::ipc::CompositorSnapshot {
            compositor_fps: 144,
            compositor_cpu_tenths: 23,
            outputs: vec![
                output_with_fps("DP-1", Some(144)),
                output_with_fps("HDMI-A-1", Some(60)),
                output_with_fps("DP-2", Some(0)),
                output_with_fps("DP-3", None),
            ],
            ..kylver_protocol::ipc::CompositorSnapshot::default()
        };
        snap.compositor = kylver_services::KylverCompositorSnapshot::from_protocol(comp);
        let node = ViewNode::Text {
            text: String::new(),
            props: Default::default(),
            align: Default::default(),
        };

        for (monitor_name, expected) in [
            ("DP-1", "144 FPS · CPU 2.3%"),
            ("HDMI-A-1", "60 FPS · CPU 2.3%"),
            ("DP-2", "0 FPS · CPU 2.3%"),
            ("DP-3", "144 FPS · CPU 2.3%"),
            ("unknown", "144 FPS · CPU 2.3%"),
        ] {
            let ctx = OverflowItemContext {
                snapshot: &snap,
                monitor_name,
            };
            assert_eq!(
                overflow_item_from_node("kylver.perf", &node, ctx)
                    .detail
                    .as_deref(),
                Some(expected),
                "unexpected overflow summary for {monitor_name}"
            );
        }
    }
}
