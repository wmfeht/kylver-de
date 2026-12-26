// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use rune::{Cursor, El, col, el, row, text};

use crate::controls::{
    action_button, card_surface, control_border, danger_action_button, group_card, option_row,
    panel_border, readable_accent_ink, row_desc_font, row_title_font,
};
use crate::host::ResetGroup;
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

pub(super) const RESET_DEFAULTS_META: SearchMeta = SearchMeta::new(
    "about-reset-defaults",
    "Reset settings to defaults",
    "Choose which setting groups to restore (theme overrides, shell.toml, keybinds.toml, or layouts.toml). Existing files are backed up first.",
    "maintenance reset defaults factory restore confirm cancel backup",
);

pub(super) fn reset_section(look: &KylverLook, query: &SearchQuery) -> Option<El> {
    if !RESET_DEFAULTS_META.matches(query) {
        return None;
    }
    let trigger = action_button(
        look,
        "about-reset-defaults".to_owned(),
        "Reset Defaults",
        Some(IconName::Trash),
        false,
        false,
        |s, _| s.arm_reset_all(),
    );
    group_card(
        look,
        vec![Some(option_row(
            look,
            RESET_DEFAULTS_META.row_spec(),
            trigger,
        ))],
    )
}

pub(crate) fn reset_confirmation_modal(state: &SettingsState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let surface_bg = if look.transparency.enabled {
        look.transparency.overlay_color(look.bg_overlay)
    } else {
        look.bg_overlay
    };
    let border = kit.alpha(c.bg_accent, 0.55);
    let ink = readable_accent_ink(look, card_surface(look), surface_bg, c.text_accent);
    let checklist = ResetGroup::ALL
        .into_iter()
        .map(|group| reset_group_row(state, look, group));
    let any_selected = state.reset_selection.any_selected();

    let dialog = col()
        .key("about-reset-dialog")
        .role("alertdialog")
        .label("Reset settings to defaults")
        .w_full()
        .max_w(500.0)
        .padding(20.0)
        .gap(14.0)
        .radius(look.round(12.0))
        .fill(surface_bg)
        .border(1.0, border)
        .modal_tx(false, |s: &mut SettingsState, _| s.cancel_reset_all())
        .child(reset_modal_header(look, ink))
        .child(
            text(
                "Select which setting groups to restore. Existing selected config files are copied to a timestamped backup directory before defaults are written.",
            )
            .font(row_desc_font(look))
            .color(c.text_muted)
            .wrap(),
        )
        .child(
            col()
                .key("about-reset-checklist")
                .w_full()
                .gap(6.0)
                .children(checklist),
        )
        .child(
            text("Display calibration (hdr.toml, monitors.toml) is not modified.")
                .font(row_desc_font(look))
                .color(c.text_muted)
                .wrap(),
        )
        .child(reset_modal_actions(look, any_selected));

    el().key("about-reset-modal-overlay")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .padding(24.0)
        .fill(look.fill.panel_scrim)
        .child(kit.elevate(dialog, &kit.elevation.overlay))
}

fn reset_modal_header(look: &KylverLook, ink: rune::Color) -> El {
    row()
        .w_full()
        .gap(12.0)
        .items_center()
        .child(look.icon_el(IconName::Warning, 20.0, ink))
        .child(
            text("Reset settings to defaults")
                .font(row_title_font(look))
                .color(ink)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .wrap(),
        )
}

fn reset_group_row(state: &SettingsState, look: &KylverLook, group: ResetGroup) -> El {
    let c = &look.kit.c;
    let checked = state.reset_selection.is_selected(group);
    let (box_fill, box_border) = if checked {
        (c.bg_accent, c.bg_accent)
    } else {
        (look.fill.muted, control_border(look))
    };
    let checkbox = el()
        .size(18.0, 18.0)
        .center()
        .radius(look.round(5.0))
        .fill(box_fill)
        .border(1.0, box_border)
        .a11y_hidden()
        .children(checked.then(|| look.icon_el(IconName::Check, 12.0, c.text_inverse)));

    row()
        .key(format!("about-reset-group-{}", group.key()))
        .role("checkbox")
        .checked(checked)
        .label(group.label().to_owned())
        .description(group.description().to_owned())
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(12.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(card_surface(look))
        .border(1.0, panel_border(look))
        .hover(c.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState| s.toggle_reset_group(group))
        .child(checkbox)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .a11y_hidden()
                .child(
                    text(group.label().to_owned())
                        .font(row_title_font(look))
                        .color(c.text_base)
                        .wrap(),
                )
                .child(
                    text(group.description().to_owned())
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .wrap(),
                ),
        )
}

fn reset_modal_actions(look: &KylverLook, any_selected: bool) -> El {
    row()
        .w_full()
        .pt(2.0)
        .gap(8.0)
        .items_center()
        .child(el().grow(1.0))
        .child(action_button(
            look,
            "about-reset-cancel".to_owned(),
            "Cancel",
            None,
            false,
            false,
            |s, _| s.cancel_reset_all(),
        ))
        .child(danger_action_button(
            look,
            "about-reset-confirm".to_owned(),
            "Confirm Reset",
            Some(IconName::Trash),
            !any_selected,
            |s, _| s.confirm_reset_all_defaults(),
        ))
}
