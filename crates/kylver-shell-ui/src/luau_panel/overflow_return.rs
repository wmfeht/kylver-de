// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{
    PanelStyle, panel_card_frame_with_effects, resolve_panel_radius, scale_text_style,
};
use kylver_luau::ExtensionManager;
use kylver_shell_core::{ComponentHost, PopupCoordinator, ShellAction, ShellDispatcher};
use rune::{Cursor, El, Spring, TextStyle, col, el, row, text};

use super::{CARD_INSET, PanelLayout};

pub(super) struct ReturnLink<'a> {
    pub(super) label: &'a str,
    pub(super) look: &'a KylverLook,
    pub(super) panel_style: PanelStyle,
}

pub(super) fn pop_overflow_return(
    extensions: &Arc<Mutex<ExtensionManager>>,
    popups: &Arc<Mutex<PopupCoordinator>>,
    dispatcher: &ShellDispatcher,
) -> bool {
    let prev_owner = {
        let mut guard = popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let old = guard.active_popout_owner().map(str::to_owned);
        guard.pop_return_popout().and(old)
    };
    let Some(old_owner) = prev_owner else {
        return false;
    };
    if let Ok(Some(h)) = crate::luau_renderer::try_extension_handle(extensions, &old_owner) {
        let _ = h.try_dispatch_action("opened_from", serde_json::json!({}));
    }
    dispatcher.dispatch(ShellAction::RequestRedraw);
    true
}

pub(super) fn render_overflow_return_link(
    extensions: Arc<Mutex<ExtensionManager>>,
    popups: Arc<Mutex<PopupCoordinator>>,
    dispatcher: ShellDispatcher,
    spec: ReturnLink<'_>,
) -> El {
    let scale = spec.panel_style.font_scale;
    let radius = resolve_panel_radius(spec.look.round(6.0), spec.panel_style.corner_radius);
    row()
        .key("luau-panel-return-overflow")
        .role("button")
        .label(format!("Back to {}", spec.label))
        .w_full()
        .h(28.0 * scale)
        .mb(6.0)
        .px(2.0)
        .gap(6.0)
        .items_center()
        .radius(radius)
        .hover_fill(spec.look.kit.c.hover)
        .press_fill(spec.look.kit.c.pressed)
        .focus_ring(2.0, -2.0, spec.look.kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .child(icon_el(
            IconName::ArrowLeft,
            14.0 * scale,
            spec.look.text_accent,
        ))
        .child(
            text(spec.label)
                .font(scale_text_style(TextStyle::new(12.0, 500.0), scale))
                .color(spec.look.text_accent)
                .truncate(),
        )
        .on_press(move |_host: &mut ComponentHost| {
            let _ = pop_overflow_return(&extensions, &popups, &dispatcher);
        })
}

pub(super) fn mount_panel_card(
    (card_key, owner_id): (&str, &str),
    layout: &PanelLayout,
    (look, panel_style): (&KylverLook, PanelStyle),
    card_children: Vec<El>,
) -> El {
    let card = panel_card_frame_with_effects(
        &format!("luau-panel-card:{card_key}"),
        owner_id,
        layout.outer_width,
        panel_style.corner_radius,
        1.0,
        look,
        Some(&look.effects),
        card_children,
    )
    .pt(CARD_INSET)
    .pr(CARD_INSET - crate::luau_scroll::PANEL_SCROLL_CLIP_GUTTER_PX)
    .pb(CARD_INSET)
    .pl(CARD_INSET)
    .motion(Spring::NONE)
    .max_h(layout.available_outer_height)
    .on_background_press(|_host: &mut ComponentHost| {});

    let backdrop = el()
        .key("luau-panel-backdrop")
        .label("Dismiss panel")
        .w_full()
        .h_full()
        .on_press(|host: &mut ComponentHost| {
            host.dispatch(ShellAction::DismissPopout);
        });

    let position = col()
        .key(format!("luau-panel-pos:{card_key}"))
        .motion(Spring::NONE)
        .absolute(layout.card_x, layout.card_y)
        .w(layout.outer_width);
    let position = if layout.bottom_aligned {
        position.h(layout.available_outer_height).justify_end()
    } else {
        position
    };
    el().key("luau-panel-root")
        .w_full()
        .h_full()
        .child(backdrop)
        .child(position.child(card))
}
