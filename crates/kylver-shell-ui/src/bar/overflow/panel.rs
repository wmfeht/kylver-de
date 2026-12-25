// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};
use std::time::Instant;

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, panel_section_header_styled, panel_separator};
use kylver_luau::ExtensionManager;
use kylver_shell_core::{
    BarAnchorRegistry, BarEdge, LUAU_PANEL_SURFACE_ID, PopoutKind, PopupCoordinator, ShellAction,
    ShellDispatcher,
};
use rune::{Cursor, El, TextStyle, col, el, row, text};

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
