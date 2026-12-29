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
    let scale = style.font_scale;
    let root = col()
        .key("bar-overflow-panel-root")
        .w(ctx.width)
        .child(overflow_header(ctx.look, &style))
        .child(panel_separator(ctx.look));

    if ctx.items.is_empty() {
        return root.child(
            text("All items fit on the bar.")
                .px(14.0 * scale)
                .py(12.0 * scale)
                .font(TextStyle::new(11.5 * scale, 400.0))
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
    let mut list = col()
        .w_full()
        .px(8.0 * scale)
        .pt(8.0 * scale)
        .pb(10.0 * scale)
        .gap(3.0 * scale);
    for (idx, item) in ctx.items.iter().enumerate() {
        let focused = ctx.focused_index == Some(idx);
        let mut content = overflow_row_content(item, focused, look, &style);
        if item.action != OverflowActionKind::ReadOnly {
            content = content
                .hover_fill(kit.alpha(look.accent, 0.14))
                .press_fill(kit.alpha(look.accent, 0.22));
        }
        let row_el = bind_overflow_action::<S>(content, item, &target, &host);
        list = list.child(row_el);
    }
    root.child(list)
}

fn overflow_header(look: &KylverLook, style: &PanelStyle) -> El {
    let scale = style.font_scale;
    let badge_radius = look.round(3.0);
    row()
        .key("bar-overflow-header")
        .w_full()
        .min_h(52.0 * scale)
        .px(14.0 * scale)
        .pt(14.0 * scale)
        .pb(14.0 * scale)
        .items_center()
        .child(
            text("More Bar Items")
                .font(TextStyle::new(13.5 * scale, 700.0))
                .color(look.text_strong),
        )
        .child(spacer())
        .child(
            el().key("bar-overflow-esc-hint")
                .min_h(20.0 * scale)
                .px(8.0 * scale)
                .py(3.0 * scale)
                .radius(badge_radius)
                .border(1.0, look.kit.alpha(look.text_base, 0.45))
                .fill(look.kit.alpha(look.text_strong, 0.08))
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
        "kylver.clipboard" => IconName::Clipboard,
        "kylver.emojis" => IconName::Smile,
        "kylver.theme-picker" => IconName::Palette,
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
        .min_h(36.0 * scale)
        .px(8.0 * scale)
        .py(6.0 * scale)
        .gap(8.0 * scale)
        .items_center()
        .radius(row_radius)
        .focusable(true)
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
            row()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .pl(16.0 * scale)
                .justify_end()
                .child(
                    text(detail)
                        .font(TextStyle::new(11.5 * scale, 400.0))
                        .color(overflow_detail_color(item, look))
                        .shrink()
                        .min_w(0.0)
                        .max_w(168.0 * scale)
                        .truncate(),
                ),
        ),
        None => content.child(spacer()),
    };

    overflow_trailing_indicator(content, item.action, look, scale)
}

fn overflow_trailing_indicator(
    content: El,
    action: OverflowActionKind,
    look: &KylverLook,
    scale: f32,
) -> El {
    match action {
        OverflowActionKind::StopRecording => content.child(
            text("Stop")
                .font(TextStyle::new(11.0 * scale, 600.0))
                .color(look.text_strong),
        ),
        OverflowActionKind::ReadOnly => content.child(el().w(13.0 * scale)),
        OverflowActionKind::OpenPanel
        | OverflowActionKind::OpenModal
        | OverflowActionKind::ToggleStayAwake => content.child(icon_el(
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
    let read_only = item.action == OverflowActionKind::ReadOnly;
    let role = if read_only { "menuitem" } else { "button" };
    let a11y_label = match &item.detail {
        Some(detail) => format!("{}: {detail}", item.label),
        None => item.label.clone(),
    };
    let bound = content.role(role).label(a11y_label).cursor(if read_only {
        Cursor::Default
    } else {
        Cursor::Pointer
    });
    if read_only {
        return bound;
    }
    let ext_id = item.id.clone();
    let action = item.action;
    let target = target.clone();
    let host = host.clone();
    bound.on_press(move |_state: &mut S| {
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
    pub tx: Option<&'a mut rune::Tx>,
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
        return handle_unregistered_overflow_key(key, ctx.tx, &ctx.dispatcher);
    };
    let items = reg.items(&ctx.monitor_name);
    let prev = reg.menu_state(&ctx.monitor_name);
    let (next, effect) = super::reduce_overflow_menu(prev, items.len(), input);
    reg.set_menu_state(&ctx.monitor_name, next);
    apply_overflow_effect(effect, &items, reg, ctx)
}

fn handle_unregistered_overflow_key(
    key: &rune::KeyEvent,
    tx: Option<&mut rune::Tx>,
    dispatcher: &ShellDispatcher,
) -> bool {
    if key.key != rune::Key::Escape {
        return false;
    }
    if let Some(tx) = tx {
        tx.focus(super::BAR_OVERFLOW_BUTTON_KEY, true);
    }
    dispatcher.dispatch(ShellAction::DismissPopout);
    true
}

fn apply_overflow_effect(
    effect: super::OverflowMenuEffect,
    items: &[OverflowItem],
    reg: &super::BarOverflowRegistry,
    ctx: OverflowKeyCtx<'_>,
) -> bool {
    match effect {
        super::OverflowMenuEffect::None => false,
        super::OverflowMenuEffect::Changed => {
            ctx.dispatcher.dispatch(ShellAction::RequestRedraw);
            true
        }
        super::OverflowMenuEffect::DismissAndReturnFocus => {
            if let Some(tx) = ctx.tx
                && reg.take_focus_return(&ctx.monitor_name)
            {
                tx.focus(super::BAR_OVERFLOW_BUTTON_KEY, true);
            }
            ctx.dispatcher.dispatch(ShellAction::DismissPopout);
            true
        }
        super::OverflowMenuEffect::Activate(idx) => {
            activate_indexed_item(items.get(idx), ctx);
            true
        }
    }
}

fn activate_indexed_item(item: Option<&OverflowItem>, ctx: OverflowKeyCtx<'_>) {
    if let Some(item) = item {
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
}

fn activate_overflow_item(
    ext_id: &str,
    action: OverflowActionKind,
    target: &OverflowTarget,
    host: &OverflowHost,
) {
    match action {
        OverflowActionKind::ReadOnly => {}
        OverflowActionKind::OpenModal => {
            host.dispatcher.dispatch(ShellAction::DismissPopout);
            host.dispatcher.dispatch(ShellAction::open_modal_with_args(
                ext_id,
                serde_json::json!({}),
            ));
        }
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
                ((360.0, 420.0), target.bar_thickness),
                &host.anchors,
            );
            let mut guard = host
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = guard.replace_with_return(PopoutKind::Card(spec), None, Instant::now());
            drop(guard);
            dispatch_ext_payload(
                &host.extensions,
                ext_id,
                "opened_from",
                serde_json::json!({
                    "id": super::BAR_OVERFLOW_OWNER_ID,
                    "label": "More Bar Items",
                }),
            );
            host.dispatcher
                .dispatch(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
        }
    }
}

fn dispatch_ext_action(extensions: &Arc<Mutex<ExtensionManager>>, ext_id: &str, action: &str) {
    dispatch_ext_payload(extensions, ext_id, action, serde_json::json!({}));
}

fn dispatch_ext_payload(
    extensions: &Arc<Mutex<ExtensionManager>>,
    ext_id: &str,
    action: &str,
    payload: serde_json::Value,
) {
    if let Ok(Some(handle)) = crate::luau_renderer::try_extension_handle(extensions, ext_id) {
        let _ = handle.try_dispatch_action(action, payload);
    }
}
