// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};
use std::time::Instant;

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, panel_separator};
use kylver_luau::ExtensionManager;
use kylver_shell_core::{
    BarAnchorRegistry, BarEdge, LUAU_PANEL_SURFACE_ID, PopoutKind, PopupCoordinator, ShellAction,
    ShellDispatcher,
};
use rune::{Color, Cursor, El, TextStyle, col, el, row, spacer, text};

use crate::luau_renderer::LuauHostTarget;

use super::OverflowTarget;
use super::registry::{OverflowActionKind, OverflowItem};

#[derive(Clone)]
struct OverflowHost {
    extensions: Arc<Mutex<ExtensionManager>>,
    popups: Arc<Mutex<PopupCoordinator>>,
    anchors: Arc<BarAnchorRegistry>,
    dispatcher: ShellDispatcher,
}

pub struct OverflowPanelCtx<'a> {
    pub items: &'a [OverflowItem],
    pub focused_index: Option<usize>,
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
        .gap(8.0 * style.font_scale)
        .child(overflow_header(ctx.look, &style))
        .child(panel_separator(ctx.look));

    if ctx.items.is_empty() {
        return root.child(
            text("All items fit on the bar.")
                .font(TextStyle::new(11.5 * style.font_scale, 400.0))
                .color(ctx.look.text_base),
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
    for (idx, item) in ctx.items.iter().enumerate() {
        let focused = ctx.focused_index == Some(idx);
        let content = overflow_row_content(item, focused, look, &style);
        let row_el = bind_overflow_action::<S>(
            content
                .hover_fill(kit.alpha(look.accent, 0.14))
                .press_fill(kit.alpha(look.accent, 0.22)),
            item,
            &target,
            &host,
        );
        list = list.child(row_el);
    }
    root.child(list)
}

fn overflow_header(look: &KylverLook, style: &PanelStyle) -> El {
    let scale = style.font_scale;
    let badge_radius = look.round(4.0);
    row()
        .key("bar-overflow-header")
        .w_full()
        .items_center()
        .child(
            text("More Bar Items")
                .font(TextStyle::new(13.0 * scale, 600.0))
                .color(look.text_strong),
        )
        .child(spacer())
        .child(
            el().key("bar-overflow-esc-hint")
                .px(6.0 * scale)
                .py(2.0 * scale)
                .radius(badge_radius)
                .border(1.0, look.border_base)
                .fill(look.kit.alpha(look.text_strong, 0.06))
                .center()
                .child(
                    text("Esc")
                        .font(TextStyle::new(10.5 * scale, 500.0))
                        .color(look.text_base),
                ),
        )
}

fn overflow_row_icon(ext_id: &str) -> IconName {
    match ext_id {
        "kylver.keyboard-layout" => IconName::Keyboard,
        "kylver.bluetooth" => IconName::Bluetooth,
        "kylver.monitor" => IconName::Monitor,
        "kylver.media" => IconName::Music,
        "kylver.perf" => IconName::Activity,
        "kylver.stay-awake" => IconName::Sun,
        "kylver.tray" => IconName::LayoutGrid,
        "kylver.indicators" => IconName::Bell,
        "kylver.audio" => IconName::Volume,
        "kylver.network" => IconName::Wifi,
        "kylver.notifications" => IconName::Bell,
        "kylver.power" => IconName::Battery,
        "kylver.capture" => IconName::Camera,
        _ => IconName::MoreHorizontal,
    }
}

fn overflow_detail_color(item: &OverflowItem, look: &KylverLook) -> Color {
    if item.id == "kylver.stay-awake" && item.detail.as_deref() == Some("On") {
        return look.text_success;
    }
    look.text_base
}

fn overflow_row_content(
    item: &OverflowItem,
    focused: bool,
    look: &KylverLook,
    style: &PanelStyle,
) -> El {
    let scale = style.font_scale;
    let row_radius = look.round(6.0);
    let icon_slot = 16.0 * scale;
    let mut content = row()
        .key(format!("bar-overflow-item:{}", item.id))
        .w_full()
        .min_h(30.0 * scale)
        .px(8.0 * scale)
        .py(5.0 * scale)
        .gap(8.0 * scale)
        .items_center()
        .radius(row_radius)
        .tab_index(0)
        .focus_ring(2.0, 0.0, look.kit.c.border_focus)
        .child(el().size(icon_slot, icon_slot).center().child(icon_el(
            overflow_row_icon(&item.id),
            14.0 * scale,
            look.text_base,
        )))
        .child(
            text(&item.label)
                .font(TextStyle::new(12.0 * scale, 600.0))
                .color(look.text_strong),
        );

    if focused {
        content = content
            .fill(look.kit.alpha(look.accent, 0.14))
            .border(2.0, look.kit.c.border_focus);
    }

    content = match &item.detail {
        Some(detail) => content.child(
            row().grow(1.0).shrink().min_w(0.0).justify_end().child(
                text(detail)
                    .font(TextStyle::new(11.5 * scale, 400.0))
                    .color(overflow_detail_color(item, look))
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
            ),
        ),
        None => content.child(spacer()),
    };

    match item.action {
        OverflowActionKind::StopRecording => content.child(
            text("Stop")
                .font(TextStyle::new(11.0 * scale, 600.0))
                .color(look.text_strong),
        ),
        _ => content.child(icon_el(
            IconName::ChevronRight,
            13.0 * scale,
            look.text_base,
        )),
    }
}

fn bind_overflow_action<S: LuauHostTarget>(
    content: El,
    item: &OverflowItem,
    target: &OverflowTarget,
    host: &OverflowHost,
) -> El {
    let ext_id = item.id.clone();
    let action = item.action;
    let target = target.clone();
    let host = host.clone();
    let role = if item.action == OverflowActionKind::ReadOnly {
        "menuitem"
    } else {
        "button"
    };
    let a11y_label = match &item.detail {
        Some(detail) => format!("{}: {detail}", item.label),
        None => item.label.clone(),
    };
    content
        .role(role)
        .label(a11y_label)
        .cursor(if item.action == OverflowActionKind::ReadOnly {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .on_press(move |_state: &mut S| {
            activate_overflow_item(&ext_id, action, &target, &host);
        })
}

pub struct OverflowActivateCtx {
    pub monitor_name: String,
    pub monitor_gid: Option<u32>,
    pub output_size: (f32, f32),
    pub bar_edge: BarEdge,
    pub bar_thickness: f32,
    pub extensions: Arc<Mutex<ExtensionManager>>,
    pub popups: Arc<Mutex<PopupCoordinator>>,
    pub anchors: Arc<BarAnchorRegistry>,
    pub dispatcher: ShellDispatcher,
}

pub fn activate_overflow_menu_item(item: &OverflowItem, ctx: OverflowActivateCtx) {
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
    activate_overflow_item(&item.id, item.action, &target, &host);
}

pub struct OverflowKeyCtx<'a> {
    pub monitor_name: String,
    pub monitor_gid: Option<u32>,
    pub output_size: (f32, f32),
    pub bar_edge: BarEdge,
    pub registry: Option<&'a super::BarOverflowRegistry>,
    pub extensions: Arc<Mutex<ExtensionManager>>,
    pub popups: Arc<Mutex<PopupCoordinator>>,
    pub anchors: Arc<BarAnchorRegistry>,
    pub dispatcher: ShellDispatcher,
}

fn overflow_menu_input(key: &rune::KeyEvent) -> Option<super::OverflowMenuInput> {
    use super::OverflowMenuInput;
    use rune::Key;
    match key.key {
        Key::Escape => Some(OverflowMenuInput::Escape),
        Key::Up => Some(OverflowMenuInput::Up),
        Key::Down => Some(OverflowMenuInput::Down),
        Key::Home => Some(OverflowMenuInput::Home),
        Key::End => Some(OverflowMenuInput::End),
        Key::Tab if key.mods.shift => Some(OverflowMenuInput::TabPrev),
        Key::Tab => Some(OverflowMenuInput::TabNext),
        Key::Enter => Some(OverflowMenuInput::Activate),
        Key::Text(ref ch) if ch == " " => Some(OverflowMenuInput::Activate),
        _ => None,
    }
}

pub fn handle_overflow_panel_key(key: &rune::KeyEvent, ctx: OverflowKeyCtx<'_>) -> bool {
    let Some(input) = overflow_menu_input(key) else {
        return false;
    };
    let Some(reg) = ctx.registry else {
        if key.key == rune::Key::Escape {
            ctx.dispatcher.dispatch(ShellAction::DismissPopout);
            return true;
        }
        return false;
    };
    let items = reg.items(&ctx.monitor_name);
    let prev = reg.menu_state(&ctx.monitor_name);
    let (next, effect) = super::reduce_overflow_menu(prev, items.len(), input);
    reg.set_menu_state(&ctx.monitor_name, next);
    match effect {
        super::OverflowMenuEffect::None => false,
        super::OverflowMenuEffect::Changed => {
            ctx.dispatcher.dispatch(ShellAction::RequestRedraw);
            true
        }
        super::OverflowMenuEffect::DismissAndReturnFocus => {
            ctx.dispatcher.dispatch(ShellAction::DismissPopout);
            true
        }
        super::OverflowMenuEffect::Activate(idx) => {
            if let Some(item) = items.get(idx) {
                let bar_thickness = ctx
                    .popups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .active()
                    .map_or(30.0, |a| a.kind.bar_geometry().1);
                activate_overflow_menu_item(
                    item,
                    OverflowActivateCtx {
                        monitor_name: ctx.monitor_name,
                        monitor_gid: ctx.monitor_gid,
                        output_size: ctx.output_size,
                        bar_edge: ctx.bar_edge,
                        bar_thickness,
                        extensions: ctx.extensions,
                        popups: ctx.popups,
                        anchors: ctx.anchors,
                        dispatcher: ctx.dispatcher.clone(),
                    },
                );
            }
            ctx.dispatcher.dispatch(ShellAction::RequestRedraw);
            true
        }
    }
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
            let spec = target.card_spec(
                ext_id,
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
