// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};
use std::time::Instant;

use kylver_kit::icons::IconName;
use kylver_kit::look::KylverLook;
use kylver_shell_core::{
    BarAnchorRegistry, BarEdge, BarSection, BarWidgetAnchor, LUAU_PANEL_SURFACE_ID, LogicalRect,
    PopoutKind, PopupCoordinator, ShellAction, ShellDispatcher,
};
use rune::El;

use crate::bar::chrome::{
    BarGlyph, BarIconButtonSpec, BarMetrics, BarSlotKind, bar_icon_button_el,
};
use crate::luau_renderer::LuauHostTarget;

use super::{BAR_OVERFLOW_BUTTON_KEY, BAR_OVERFLOW_OWNER_ID, OverflowTarget};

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
    pub overflow: Option<super::BarOverflowRegistry>,
    pub dispatcher: ShellDispatcher,
}

pub fn render_overflow_button<S: LuauHostTarget>(ctx: OverflowButtonCtx<'_>) -> El {
    let label = format!("Show {} more bar items", ctx.count);
    let mut metrics = ctx.metrics;
    metrics.corner_radius = ctx.look.round(4.0).min(8.0);
    let spec = BarIconButtonSpec {
        key: BAR_OVERFLOW_BUTTON_KEY,
        a11y_label: &label,
        glyph: BarGlyph::Lucide(IconName::MoreHorizontal),
        slot: BarSlotKind::Status,
        bar_edge: ctx.edge,
        active: ctx.active,
        icon_color: None,
        accent_color: None,
        metrics,
    };
    let target = OverflowTarget {
        monitor_name: ctx.monitor_name,
        monitor_gid: ctx.monitor_gid,
        output_size: ctx.output_size,
        bar_edge: ctx.edge,
        bar_thickness: ctx.bar_thickness,
    };
    let button = bar_icon_button_el(spec, ctx.look).focusable(true);
    let button = if ctx.active {
        button.no_focus_ring()
    } else {
        button.focus_ring(2.0, -2.0, ctx.look.kit.c.border_focus)
    };
    let button = attach_toggle_handler::<S>(
        button,
        &target,
        ctx.floating_margins,
        ToggleWiring {
            anchors: ctx.anchors.clone(),
            popups: ctx.popups,
            overflow: ctx.overflow,
            dispatcher: ctx.dispatcher,
        },
    );
    attach_overflow_anchor::<S>(
        button,
        target,
        (ctx.floating_margins, ctx.bleed_px, ctx.output_local_layout),
        ctx.anchors,
    )
}

struct ToggleWiring {
    anchors: Arc<BarAnchorRegistry>,
    popups: Option<Arc<Mutex<PopupCoordinator>>>,
    overflow: Option<super::BarOverflowRegistry>,
    dispatcher: ShellDispatcher,
}

fn attach_toggle_handler<S: LuauHostTarget>(
    button: El,
    target: &OverflowTarget,
    floating_margins: Option<(f32, f32)>,
    wiring: ToggleWiring,
) -> El {
    let ToggleWiring {
        anchors,
        popups,
        overflow,
        dispatcher,
    } = wiring;
    let target = target.clone();
    button.on_press(move |_state: &mut S| {
        if let Some(reg) = overflow.as_ref() {
            reg.reset_menu_focus(&target.monitor_name);
        }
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
    button.on_layout_tx(move |_state: &mut S, rect: [f32; 4], tx: &mut rune::Tx| {
        if !output_local_layout {
            tx.live_only();
        }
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
    let spec = target.card_spec(
        BAR_OVERFLOW_OWNER_ID,
        (
            (320.0, 380.0),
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

fn clearance_from_edge(edge: BarEdge, thickness: f32, floating_margins: Option<(f32, f32)>) -> f32 {
    let margin =
        floating_margins.map_or(0.0, |(mx, my)| if edge.is_horizontal() { my } else { mx });
    (thickness + margin).ceil()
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
