// SPDX-License-Identifier: MIT

use kylver_kit::icons::{self, IconName};
use kylver_kit::look::{BASE_RADIUS, KylverLook};
use kylver_kit::panel_ui::scale_text_style;
use kylver_services::launcher::MenuKind;
use rune::{El, Tx};
use rune_kit::{Kit, MenuItem as KitMenuItem, Radius, context_menu};

use super::radius_px;
use crate::start_menu::state::{
    ContextMenuOrigin, QUERY_FIELD_KEY, StartMenuState, is_hideable_app,
};

#[must_use]
fn context_menu_kit(look: &KylverLook) -> Kit {
    let mut kit = look.kit.clone();
    let scale = look.font_scale();
    kit.ty.ui = scale_text_style(kit.ty.ui, scale);
    kit.ty.ui_medium = scale_text_style(kit.ty.ui_medium, scale);
    kit.ty.ui_compact = scale_text_style(kit.ty.ui_compact, scale);
    kit.ty.small = scale_text_style(kit.ty.small, scale);
    kit.ty.small_medium = scale_text_style(kit.ty.small_medium, scale);
    kit.ty.mono = scale_text_style(kit.ty.mono, scale);
    kit.radius = Radius {
        xs: radius_px(look, BASE_RADIUS.xs),
        sm: radius_px(look, BASE_RADIUS.sm),
        md: radius_px(look, BASE_RADIUS.md),
        lg: radius_px(look, BASE_RADIUS.lg),
        xl: radius_px(look, BASE_RADIUS.xl),
    };
    if look.transparency.enabled {
        let cap = look.transparency.overlay_opacity.clamp(0.0, 1.0);
        for slot in [
            &mut kit.c.page,
            &mut kit.c.bg_base,
            &mut kit.c.bg_deep,
            &mut kit.c.surface_raised,
            &mut kit.c.surface_raised_base,
            &mut kit.c.surface_weak,
            &mut kit.c.layer_01,
            &mut kit.c.layer_02,
        ] {
            slot.a = slot.a.min(cap);
        }
    } else {
        for slot in [
            &mut kit.c.page,
            &mut kit.c.bg_base,
            &mut kit.c.bg_deep,
            &mut kit.c.surface_raised,
            &mut kit.c.surface_raised_base,
            &mut kit.c.surface_weak,
            &mut kit.c.layer_01,
            &mut kit.c.layer_02,
        ] {
            slot.a = 1.0;
        }
    }
    kit
}

pub(super) fn attach_context_menu(
    state: &StartMenuState,
    look: &KylverLook,
    trigger: El,
    layer: &mut Vec<El>,
) -> El {
    let kit = context_menu_kit(look);
    let active_ctx = state
        .context_menu
        .as_ref()
        .filter(|ctx| state.is_context_menu_valid(ctx));
    let point = active_ctx.map(|m| m.point);
    let mut menu = context_menu("startmenu-ctx", trigger, point)
        .label("Item actions")
        .standard()
        .min_width(184.0)
        .modal_secondary_repost(true)
        .on_close_tx(|s: &mut StartMenuState, tx: &mut Tx| {
            s.close_context_menu_with_tx(Some(tx));
            tx.focus(QUERY_FIELD_KEY, true);
        });

    if let Some(ctx) = active_ctx {
        menu = populate_context_menu(menu, state, ctx);
    }

    menu.build(&kit, layer)
}

fn can_launch_on_discrete_gpu(state: &StartMenuState, item_id: &str, is_container: bool) -> bool {
    !is_container
        && state.has_discrete_gpu()
        && state
            .launcher
            .menu_tree
            .get(item_id)
            .is_some_and(|entry| entry.kind == MenuKind::App)
}

fn populate_context_menu(
    menu: rune_kit::Menu,
    state: &StartMenuState,
    ctx: &crate::start_menu::state::ContextMenuState,
) -> rune_kit::Menu {
    let item_id = ctx.item_id.clone();
    let label = ctx.label.clone();
    let is_pinned = state.launcher.pins.is_pinned(&item_id);
    let is_app = state
        .launcher
        .menu_tree
        .get(&item_id)
        .is_some_and(|entry| is_hideable_app(entry.kind, &entry.app_id));
    let show_discrete_gpu = can_launch_on_discrete_gpu(state, &item_id, ctx.is_container);
    let open_label = if ctx.is_container { "Open" } else { "Launch" };

    match ctx.origin {
        ContextMenuOrigin::MenuItem => {
            let mut m = menu.item(pin_action(item_id.clone(), label, is_pinned));
            if is_app {
                m = m.item(customize_action(item_id.clone()));
            }
            let mut m = add_launch_items(
                m.separator(),
                item_id.clone(),
                open_label,
                show_discrete_gpu,
            );
            if is_app {
                m = m.separator().item(hide_action(item_id));
            }
            m
        }
        ContextMenuOrigin::PinnedTile { .. } => {
            let mut m = add_launch_items(menu, item_id.clone(), open_label, show_discrete_gpu);
            if is_app {
                m = m.item(customize_action(item_id.clone()));
            }
            m = m.separator().item(pin_action(item_id.clone(), label, true));
            if is_app {
                m = m.item(hide_action(item_id));
            }
            m
        }
    }
}

fn add_launch_items(
    menu: rune_kit::Menu,
    item_id: String,
    open_label: &'static str,
    show_discrete_gpu: bool,
) -> rune_kit::Menu {
    let m = menu.item(launch_action(item_id.clone(), open_label));
    if show_discrete_gpu {
        m.item(launch_discrete_gpu_action(item_id))
    } else {
        m
    }
}

fn pin_action(item_id: String, label: String, pinned: bool) -> KitMenuItem {
    if pinned {
        KitMenuItem::new("Unpin from Start")
            .key("ctx-unpin")
            .icon(icons::icon(IconName::PinOff))
            .danger(true)
            .on_select_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
                s.close_context_menu_with_tx(Some(tx));
                s.unpin_item_with_feedback(&item_id, &label);
                tx.focus(QUERY_FIELD_KEY, true);
            })
    } else {
        KitMenuItem::new("Pin to Start")
            .key("ctx-pin")
            .icon(icons::icon(IconName::Pin))
            .on_select_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
                s.close_context_menu_with_tx(Some(tx));
                s.pin_item_with_feedback(&item_id, &label);
                tx.focus(QUERY_FIELD_KEY, true);
            })
    }
}

fn customize_action(item_id: String) -> KitMenuItem {
    KitMenuItem::new("Customize…")
        .key("ctx-customize")
        .icon(icons::icon(IconName::Palette))
        .on_select_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
            s.close_context_menu_with_tx(Some(tx));
            s.open_customize_for_app(&item_id, Some(tx));
        })
}

fn hide_action(item_id: String) -> KitMenuItem {
    KitMenuItem::new("Hide from launcher")
        .key("ctx-hide")
        .icon(icons::icon(IconName::EyeOff))
        .on_select_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
            s.close_context_menu_with_tx(Some(tx));
            s.hide_item_with_feedback(&item_id, Some(tx));
        })
}

fn launch_action(launch_id: String, open_label: &'static str) -> KitMenuItem {
    KitMenuItem::new(open_label)
        .key("ctx-launch")
        .icon(icons::icon(IconName::ChevronRight))
        .on_select_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
            let shift_held = tx.mods().shift;
            s.close_context_menu_with_tx(Some(tx));
            s.activate_item_by_id_with_shift(&launch_id, shift_held, Some(tx));
        })
}

fn launch_discrete_gpu_action(launch_id: String) -> KitMenuItem {
    KitMenuItem::new("Launch on Discrete GPU")
        .key("ctx-launch-dgpu")
        .icon(icons::icon(IconName::Zap))
        .on_select_tx(move |s: &mut StartMenuState, tx: &mut Tx| {
            s.close_context_menu_with_tx(Some(tx));
            s.launch_item_on_discrete_gpu(&launch_id, Some(tx));
        })
}
