// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, panel_section_header_styled, panel_separator};
use kylver_luau::{ExtensionManager, ViewNode};
use kylver_services::ShellSnapshot;
use kylver_shell_core::{
    BarAnchorRegistry, BarEdge, BarSection, BarWidgetAnchor, LUAU_PANEL_SURFACE_ID, LogicalRect,
    PopoutKind, PopupCardSpec, PopupCoordinator, ShellAction, ShellDispatcher,
};
use rune::{Cursor, El, TextStyle, col, el, row, text};

use crate::bar::chrome::{
    BarGlyph, BarIconButtonSpec, BarMetrics, BarSlotKind, bar_icon_button_el,
};
use crate::luau_renderer::LuauHostTarget;

pub const BAR_OVERFLOW_OWNER_ID: &str = "kylver.bar-overflow";
pub const BAR_OVERFLOW_BUTTON_KEY: &str = "bar-overflow-btn";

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

#[derive(Clone)]
struct OverflowTarget {
    monitor_name: String,
    monitor_gid: Option<u32>,
    output_size: (f32, f32),
    bar_edge: BarEdge,
    bar_thickness: f32,
}

#[derive(Clone)]
struct OverflowHost {
    extensions: Arc<Mutex<ExtensionManager>>,
    popups: Arc<Mutex<PopupCoordinator>>,
    anchors: Arc<BarAnchorRegistry>,
    dispatcher: ShellDispatcher,
}

pub struct OverflowButtonCtx<'a> {
    pub monitor_name: String,
    pub monitor_gid: Option<u32>,
    pub output_size: (f32, f32),
    pub edge: BarEdge,
    pub metrics: BarMetrics,
    pub bar_thickness: f32,
    pub floating_margins: Option<(f32, f32)>,
    pub bleed_px: f32,
    pub output_local_layout: bool,
    pub active: bool,
    pub count: usize,
    pub look: &'a KylverLook,
    pub anchors: Arc<BarAnchorRegistry>,
    pub popups: Option<Arc<Mutex<PopupCoordinator>>>,
    pub dispatcher: ShellDispatcher,
}

pub fn render_overflow_button<S: LuauHostTarget>(ctx: OverflowButtonCtx<'_>) -> El {
    let label = format!("Show {} more bar items", ctx.count);
    let spec = BarIconButtonSpec {
        key: BAR_OVERFLOW_BUTTON_KEY,
        a11y_label: &label,
        glyph: BarGlyph::Lucide(IconName::MoreHorizontal),
        slot: BarSlotKind::Status,
        bar_edge: ctx.edge,
        active: ctx.active,
        icon_color: None,
        accent_color: None,
        metrics: ctx.metrics,
    };
    let target = OverflowTarget {
        monitor_name: ctx.monitor_name,
        monitor_gid: ctx.monitor_gid,
        output_size: ctx.output_size,
        bar_edge: ctx.edge,
        bar_thickness: ctx.bar_thickness,
    };
    let button = bar_icon_button_el(spec, ctx.look);
    let button = attach_toggle_handler::<S>(
        button,
        &target,
        ctx.floating_margins,
        (ctx.anchors.clone(), ctx.popups, ctx.dispatcher),
    );
    attach_overflow_anchor::<S>(
        button,
        target,
        (ctx.floating_margins, ctx.bleed_px, ctx.output_local_layout),
        ctx.anchors,
    )
}

fn attach_toggle_handler<S: LuauHostTarget>(
    button: El,
    target: &OverflowTarget,
    floating_margins: Option<(f32, f32)>,
    wiring: (
        Arc<BarAnchorRegistry>,
        Option<Arc<Mutex<PopupCoordinator>>>,
        ShellDispatcher,
    ),
) -> El {
    let (anchors, popups, dispatcher) = wiring;
    let target = target.clone();
    button.on_press(move |_state: &mut S| {
        if let Some(popups) = popups.as_ref() {
            toggle_overflow_popup(&target, floating_margins, &anchors, popups);
            dispatcher.dispatch(popout_action(popups));
        }
    })
}

fn attach_overflow_anchor<S: LuauHostTarget>(
    button: El,
    target: OverflowTarget,
    placement: (Option<(f32, f32)>, f32, bool),
    anchors: Arc<BarAnchorRegistry>,
) -> El {
    let (floating_margins, bleed_px, output_local_layout) = placement;
    button.on_layout(move |_state: &mut S, rect: [f32; 4]| {
        let local = LogicalRect::from_array(rect);
        let translated = if output_local_layout {
            local
        } else {
            kylver_shell_core::translate_bar_rect_to_monitor_with_bleed(
                local,
                target.bar_edge,
                target.bar_thickness,
                floating_margins,
                target.output_size,
                bleed_px,
            )
        };
        anchors.record(BarWidgetAnchor {
            owner_id: BAR_OVERFLOW_OWNER_ID.to_owned(),
            monitor_name: target.monitor_name.clone(),
            monitor_global_id: target.monitor_gid,
            section: BarSection::Right,
            order: usize::MAX,
            rect: translated,
            has_panel: true,
        });
    })
}

fn toggle_overflow_popup(
    target: &OverflowTarget,
    floating_margins: Option<(f32, f32)>,
    anchors: &BarAnchorRegistry,
    popups: &Arc<Mutex<PopupCoordinator>>,
) {
    let mut guard = popups
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.active().is_some_and(|a| {
        a.kind.owner_id() == BAR_OVERFLOW_OWNER_ID
            && a.kind.monitor_global_id() == target.monitor_gid
    }) {
        let _ = guard.dismiss();
        return;
    }
    let spec = overflow_card_spec(
        BAR_OVERFLOW_OWNER_ID,
        target,
        (
            (280.0, 260.0),
            clearance_from_edge(target.bar_edge, target.bar_thickness, floating_margins),
        ),
        anchors,
    );
    let _ = guard.request_popout(PopoutKind::Card(spec), false, Instant::now());
}

fn popout_action(popups: &Arc<Mutex<PopupCoordinator>>) -> ShellAction {
    let active = popups
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .active_popout_owner()
        .is_some();
    if active {
        ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned())
    } else {
        ShellAction::DismissPopout
    }
}

fn overflow_card_spec(
    owner_id: &str,
    target: &OverflowTarget,
    (size, clearance): ((f32, f32), f32),
    anchors: &BarAnchorRegistry,
) -> PopupCardSpec {
    let anchor_rect = anchors
        .get(
            Some(&target.monitor_name),
            target.monitor_gid,
            BAR_OVERFLOW_OWNER_ID,
        )
        .map_or_else(LogicalRect::default, |entry| entry.rect);
    PopupCardSpec {
        owner_id: owner_id.to_owned(),
        panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
        section: BarSection::Right,
        anchor_rect,
        size,
        max_height: None,
        bar_edge: target.bar_edge,
        bar_thickness: clearance,
        gaps_out: 6.0,
        monitor_size: target.output_size,
        monitor_global_id: target.monitor_gid,
        outside_click_dismiss: true,
    }
}

fn clearance_from_edge(edge: BarEdge, thickness: f32, floating_margins: Option<(f32, f32)>) -> f32 {
    let margin =
        floating_margins.map_or(0.0, |(mx, my)| if edge.is_horizontal() { my } else { mx });
    (thickness + margin).ceil()
}

pub struct OverflowPanelCtx<'a> {
    pub items: &'a [OverflowItem],
    pub monitor_name: String,
    pub monitor_gid: Option<u32>,
    pub output_size: (f32, f32),
    pub bar_edge: BarEdge,
    pub bar_thickness: f32,
    pub width: f32,
    pub look: &'a KylverLook,
    pub extensions: Arc<Mutex<ExtensionManager>>,
    pub popups: Arc<Mutex<PopupCoordinator>>,
    pub anchors: Arc<BarAnchorRegistry>,
    pub dispatcher: ShellDispatcher,
}

pub fn render_overflow_panel<S: LuauHostTarget>(ctx: OverflowPanelCtx<'_>) -> El {
    let style = PanelStyle::from_look(ctx.look);
    let root = col()
        .key("bar-overflow-panel-root")
        .w(ctx.width)
        .gap(6.0 * style.font_scale)
        .child(panel_section_header_styled(
            "bar-overflow-header",
            "More Bar Items",
            None,
            ctx.look,
            style,
        ))
        .child(panel_separator(ctx.look));

    if ctx.items.is_empty() {
        return root.child(
            text("All items fit on the bar.")
                .font(TextStyle::new(11.0 * style.font_scale, 400.0))
                .color(ctx.look.text_muted),
        );
    }

    let target = OverflowTarget {
        monitor_name: ctx.monitor_name,
        monitor_gid: ctx.monitor_gid,
        output_size: ctx.output_size,
        bar_edge: ctx.bar_edge,
        bar_thickness: ctx.bar_thickness,
    };
    let host = OverflowHost {
        extensions: ctx.extensions,
        popups: ctx.popups,
        anchors: ctx.anchors,
        dispatcher: ctx.dispatcher,
    };
    let look = ctx.look;
    let kit = &look.kit;
    let mut list = col().w_full().gap(2.0 * style.font_scale);
    for item in ctx.items {
        let content = overflow_row_content(item, look, &style);
        let row = if item.action == OverflowActionKind::ReadOnly {
            content
        } else {
            bind_overflow_action::<S>(
                content
                    .hover_fill(kit.alpha(look.text_strong, 0.08))
                    .press_fill(kit.alpha(look.text_strong, 0.16)),
                item,
                &target,
                &host,
            )
        };
        list = list.child(row);
    }
    root.child(list)
}

fn overflow_row_content(item: &OverflowItem, look: &KylverLook, style: &PanelStyle) -> El {
    let mut content = row()
        .key(format!("bar-overflow-item:{}", item.id))
        .w_full()
        .px(8.0 * style.font_scale)
        .py(6.0 * style.font_scale)
        .gap(8.0 * style.font_scale)
        .items_center()
        .radius(6.0 * style.font_scale)
        .child(
            text(&item.label)
                .font(TextStyle::new(12.0 * style.font_scale, 500.0))
                .color(look.text_strong),
        );

    content = match &item.detail {
        Some(detail) => content.child(
            text(detail)
                .font(TextStyle::new(11.0 * style.font_scale, 400.0))
                .color(look.text_muted)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        ),
        None => content.child(el().grow(1.0)),
    };

    match item.action {
        OverflowActionKind::OpenPanel => content.child(icon_el(
            IconName::ChevronRight,
            13.0 * style.font_scale,
            look.text_muted,
        )),
        OverflowActionKind::StopRecording => content.child(
            text("Stop")
                .font(TextStyle::new(11.0 * style.font_scale, 600.0))
                .color(look.border_danger),
        ),
        _ => content,
    }
}

fn bind_overflow_action<S: LuauHostTarget>(
    content: El,
    item: &OverflowItem,
    target: &OverflowTarget,
    host: &OverflowHost,
) -> El {
    if item.action == OverflowActionKind::ReadOnly {
        return content;
    }
    let ext_id = item.id.clone();
    let action = item.action;
    let target = target.clone();
    let host = host.clone();
    content
        .role("button")
        .label(item.label.clone())
        .cursor(Cursor::Pointer)
        .on_press(move |_state: &mut S| {
            activate_overflow_item(&ext_id, action, &target, &host);
        })
}

fn activate_overflow_item(
    ext_id: &str,
    action: OverflowActionKind,
    target: &OverflowTarget,
    host: &OverflowHost,
) {
    match action {
        OverflowActionKind::ReadOnly => {}
        OverflowActionKind::ToggleStayAwake => {
            dispatch_ext_action(&host.extensions, ext_id, "toggle");
            host.dispatcher.dispatch(ShellAction::DismissPopout);
        }
        OverflowActionKind::StopRecording => {
            dispatch_ext_action(&host.extensions, ext_id, "stop_recording");
            host.dispatcher.dispatch(ShellAction::DismissPopout);
        }
        OverflowActionKind::OpenPanel => {
            let spec = overflow_card_spec(
                ext_id,
                target,
                ((330.0, 420.0), target.bar_thickness),
                &host.anchors,
            );
            let mut guard = host
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = guard.request_popout(PopoutKind::Card(spec), false, Instant::now());
            drop(guard);
            host.dispatcher
                .dispatch(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
        }
    }
}

fn dispatch_ext_action(extensions: &Arc<Mutex<ExtensionManager>>, ext_id: &str, action: &str) {
    if let Ok(Some(handle)) = crate::luau_renderer::try_extension_handle(extensions, ext_id) {
        let _ = handle.try_dispatch_action(action, serde_json::json!({}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target_with_anchor(
        anchors: &BarAnchorRegistry,
        name: &str,
        gid: Option<u32>,
        x: f32,
    ) -> OverflowTarget {
        let target = OverflowTarget {
            monitor_name: name.to_owned(),
            monitor_gid: gid,
            output_size: (1024.0, 720.0),
            bar_edge: BarEdge::Top,
            bar_thickness: 30.0,
        };
        anchors.record(BarWidgetAnchor {
            owner_id: BAR_OVERFLOW_OWNER_ID.to_owned(),
            monitor_name: name.to_owned(),
            monitor_global_id: gid,
            section: BarSection::Right,
            order: usize::MAX,
            rect: LogicalRect {
                x,
                y: 0.0,
                width: 24.0,
                height: 24.0,
            },
            has_panel: true,
        });
        target
    }

    fn active_overflow(popups: &Arc<Mutex<PopupCoordinator>>) -> Option<(String, Option<u32>)> {
        popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active()
            .map(|a| (a.kind.owner_id().to_owned(), a.kind.monitor_global_id()))
    }

    #[test]
    fn toggle_overflow_popup_toggles_same_monitor_and_replaces_other_monitor() {
        let anchors = BarAnchorRegistry::new();
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let mon_a = target_with_anchor(&anchors, "DP-1", Some(1), 980.0);
        let mon_b = target_with_anchor(&anchors, "HDMI-A-1", Some(2), 960.0);

        toggle_overflow_popup(&mon_a, None, &anchors, &popups);
        assert_eq!(
            active_overflow(&popups),
            Some((BAR_OVERFLOW_OWNER_ID.to_owned(), Some(1)))
        );

        toggle_overflow_popup(&mon_b, None, &anchors, &popups);
        assert_eq!(
            active_overflow(&popups),
            Some((BAR_OVERFLOW_OWNER_ID.to_owned(), Some(2)))
        );

        toggle_overflow_popup(&mon_b, None, &anchors, &popups);
        assert_eq!(active_overflow(&popups), None);
    }

    #[test]
    fn toggle_overflow_popup_distinguishes_bound_and_unbound_monitor_ids() {
        let anchors = BarAnchorRegistry::new();
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let bound = target_with_anchor(&anchors, "DP-1", Some(1), 980.0);
        let unbound = target_with_anchor(&anchors, "DP-2", None, 950.0);

        toggle_overflow_popup(&bound, None, &anchors, &popups);
        assert_eq!(
            active_overflow(&popups),
            Some((BAR_OVERFLOW_OWNER_ID.to_owned(), Some(1)))
        );

        toggle_overflow_popup(&unbound, None, &anchors, &popups);
        assert_eq!(
            active_overflow(&popups),
            Some((BAR_OVERFLOW_OWNER_ID.to_owned(), None))
        );

        toggle_overflow_popup(&unbound, None, &anchors, &popups);
        assert_eq!(active_overflow(&popups), None);
    }
}
