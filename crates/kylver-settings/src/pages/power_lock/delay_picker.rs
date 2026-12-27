// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use rune::{Color, Cursor, El, Key, KeyEvent, ScrollSpec, Tx, col, row, text};
use rune_kit::{Placement, popover};

use crate::controls::{
    MIN_BODY_CONTRAST, card_surface, composite_srgb_over, control_border, linear_contrast_ratio,
    linear_luminance, mix_srgb, readable_body_ink, small_medium_font,
};
use crate::state::SettingsState;

use super::idle_model::{
    IdleStage, IdleStageItem, format_delay_label, preset_delays_for, step_delay,
};

const DELAY_PICKER_WIDTH: f32 = 108.0;
const DELAY_PICKER_HEIGHT: f32 = 32.0;

pub(super) struct DelayPickerSpec<'a> {
    item: IdleStageItem,
    shared_peers: &'a [&'static str],
    id: String,
    toggle_key: String,
    is_open: bool,
}

impl<'a> DelayPickerSpec<'a> {
    pub(super) fn new(
        state: &SettingsState,
        item: IdleStageItem,
        shared_peers: &'a [&'static str],
    ) -> Self {
        let id = format!("{}-delay", item.stage.key());
        let toggle_key = format!("settings-delay-picker-{}", item.stage.key());
        let is_open = item.enabled && state.open_choice.as_deref() == Some(id.as_str());
        Self {
            item,
            shared_peers,
            id,
            toggle_key,
            is_open,
        }
    }
}

pub(super) fn delay_accessibility_description(
    item: IdleStageItem,
    shared_peers: &[&'static str],
) -> String {
    let delay_text = format_delay_label(item.display_secs);
    if !item.enabled {
        return format!(
            "Disabled. Saved delay: {delay_text} after the last keyboard or pointer input"
        );
    }
    if shared_peers.is_empty() {
        format!("{delay_text} after the last keyboard or pointer input")
    } else {
        format!(
            "{delay_text} after the last keyboard or pointer input; same time as {}",
            shared_peers.join(", ")
        )
    }
}

pub(super) fn stage_delay_picker(
    look: &KylverLook,
    spec: &DelayPickerSpec<'_>,
    menu_layer: &mut Vec<El>,
) -> El {
    let item = spec.item;
    let colors = picker_colors(look, item.enabled, spec.is_open);
    let mut btn = picker_trigger(look, spec, colors);
    if item.enabled {
        btn = attach_picker_interactions(btn, look, spec);
    }
    if spec.is_open {
        menu_layer.push(delay_popover(look, spec));
    }
    btn
}

fn picker_trigger(
    look: &KylverLook,
    spec: &DelayPickerSpec<'_>,
    (fill, border, ink): (Color, Color, Color),
) -> El {
    let item = spec.item;
    let chevron = col()
        .gap(0.0)
        .center()
        .child(look.icon_el(IconName::ChevronUp, 10.0, ink))
        .child(look.icon_el(IconName::ChevronDown, 10.0, ink));
    row()
        .key(spec.toggle_key.clone())
        .role("button")
        .label(format!("{} delay", item.stage.title()))
        .description(delay_accessibility_description(item, spec.shared_peers))
        .checked(spec.is_open)
        .w(DELAY_PICKER_WIDTH)
        .h(DELAY_PICKER_HEIGHT)
        .px(10.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .focus_ring(2.0, -2.0, look.kit.c.border_focus)
        .focusable(item.enabled)
        .disabled(!item.enabled)
        .child(
            row().grow(1.0).center().child(
                text(format_delay_label(item.display_secs))
                    .key(format!("{}-delay-value", item.stage.key()))
                    .font(small_medium_font(look))
                    .color(ink)
                    .a11y_hidden(),
            ),
        )
        .child(chevron)
}

fn attach_picker_interactions(btn: El, look: &KylverLook, spec: &DelayPickerSpec<'_>) -> El {
    let stage = spec.item.stage;
    let current_secs = spec.item.display_secs;
    let id_toggle = spec.id.clone();
    btn.cursor(Cursor::Pointer)
        .hover(look.kit.c.hover)
        .press(look.fill.highlight)
        .press_on_return()
        .on_key(move |s: &mut SettingsState, ev: &KeyEvent, _| {
            handle_picker_key(s, stage, current_secs, ev)
        })
        .on_press(move |s: &mut SettingsState| {
            s.close_font_pickers();
            s.startup_app_picker.close();
            s.open_choice = if s.open_choice.as_deref() == Some(id_toggle.as_str()) {
                None
            } else {
                Some(id_toggle.clone())
            };
        })
}

fn handle_picker_key(
    s: &mut SettingsState,
    stage: IdleStage,
    current_secs: u64,
    ev: &KeyEvent,
) -> bool {
    let delta = match ev.key {
        Key::Up => 1,
        Key::Down => -1,
        _ => return false,
    };
    let next = step_delay(stage, current_secs, delta);
    s.set_idle_stage_secs(stage, next);
    true
}

fn picker_colors(look: &KylverLook, enabled: bool, is_open: bool) -> (Color, Color, Color) {
    let c = &look.kit.c;
    let card_bg = card_surface(look);
    if !enabled {
        let fill = Color::TRANSPARENT;
        let ink = disabled_picker_ink(look, card_bg, fill);
        return (fill, c.border_muted, ink);
    }
    if is_open {
        let fill = look.fill.highlight;
        let ink = readable_body_ink(look, card_bg, fill, c.text_accent);
        return (fill, c.border_active, ink);
    }
    let fill = look.transparency.opaque(c.bg_base);
    let ink = readable_body_ink(look, card_bg, fill, c.text_base);
    (fill, control_border(look), ink)
}

fn disabled_picker_ink(look: &KylverLook, card_bg: Color, fill: Color) -> Color {
    let c = &look.kit.c;
    let base_bg = look.transparency.opaque(c.bg_base);
    let opaque_card = composite_srgb_over(card_bg, base_bg);
    let surface = composite_srgb_over(fill, opaque_card);
    let enabled_ink = readable_body_ink(look, card_bg, base_bg, c.text_base);
    let enabled_lum = linear_luminance(composite_srgb_over(enabled_ink, base_bg));

    let is_readable_and_subdued = |cand: Color| {
        let comp = composite_srgb_over(cand, surface);
        let contrast_ok = linear_contrast_ratio(comp, surface) >= MIN_BODY_CONTRAST;
        let cand_lum = linear_luminance(comp);
        let subdued = if look.is_light {
            cand_lum > enabled_lum
        } else {
            cand_lum < enabled_lum
        };
        contrast_ok && subdued
    };

    if is_readable_and_subdued(c.text_muted) {
        return c.text_muted;
    }
    // Step gradually toward enabled_ink so disabled text hits 4.5:1 without jumping to text_strong.
    for start in [c.text_muted, surface] {
        for step in 1..=255 {
            let candidate = mix_srgb(start, enabled_ink, step as f32 / 255.0);
            if is_readable_and_subdued(candidate) {
                return candidate;
            }
        }
    }
    c.text_muted
}

fn delay_option_row(look: &KylverLook, spec: &DelayPickerSpec<'_>, idx: usize, secs: u64) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let stage = spec.item.stage;
    let selected = secs == spec.item.display_secs;
    let label = format_delay_label(secs);
    let anchor = spec.toggle_key.clone();
    row()
        .key(format!("settings-delay-{}-opt-{idx}", stage.key()))
        .role("menuitemradio")
        .label(label.clone())
        .checked(selected)
        .w_full()
        .min_h(28.0)
        .px(look.space.sm)
        .py(look.space.xs)
        .gap(10.0)
        .items_center()
        .radius(kit.radius.sm)
        .hover(c.hover)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            s.open_choice = None;
            s.set_idle_stage_secs(stage, secs);
            tx.return_focus(anchor.clone(), true);
        })
        .child(
            text(label)
                .font(small_medium_font(look))
                .color(c.text_base)
                .grow(1.0)
                .a11y_hidden(),
        )
        .children(selected.then(|| look.icon_el(IconName::Check, 14.0, c.icon_accent)))
}

fn delay_popover(look: &KylverLook, spec: &DelayPickerSpec<'_>) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let anchor_dismiss = spec.toggle_key.clone();
    let rows: Vec<El> = preset_delays_for(spec.item.stage, spec.item.display_secs)
        .into_iter()
        .enumerate()
        .map(|(idx, secs)| delay_option_row(look, spec, idx, secs))
        .collect();

    let body = col()
        .key(format!("settings-choice-{}-menu", spec.id))
        .role("menu")
        .label(format!("{} delay", spec.item.stage.title()))
        .min_w(DELAY_PICKER_WIDTH)
        .max_h(280.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .modal_tx(true, move |s: &mut SettingsState, tx: &mut Tx| {
            s.open_choice = None;
            tx.focus(anchor_dismiss.clone(), true);
        })
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .padding(look.space.xs)
                .gap(look.space.xxs)
                .children(rows),
        );

    let opaque_fill = Color {
        a: 1.0,
        ..look.transparency.opaque(c.surface_raised)
    };
    let border = if look.transparency.enabled {
        look.transparency
            .frosted_border(kit.alpha(c.std_border, 0.5))
    } else {
        c.border_base
    };
    let surface = popover::raised(kit, body, kit.radius.md)
        .fill(opaque_fill)
        .border(1.0, border);
    popover::anchored(
        kit,
        surface,
        &spec.toggle_key,
        Placement::BottomStart,
        look.space.xs,
    )
}

#[cfg(test)]
mod tests {
    use kylver_tokens::bundled_presets;

    use super::*;

    #[test]
    fn disabled_picker_subdued_hierarchy_and_contrast_across_presets() {
        for tokens in bundled_presets() {
            let look = KylverLook::from_tokens_with_focus(&tokens, true);
            let base_bg = look.transparency.opaque(look.kit.c.bg_base);
            let card_bg = composite_srgb_over(card_surface(&look), base_bg);

            let (dis_fill, _dis_border, dis_ink) = picker_colors(&look, false, false);
            let (en_fill, _en_border, en_ink) = picker_colors(&look, true, false);

            let dis_bg = composite_srgb_over(dis_fill, card_bg);
            let en_bg = composite_srgb_over(en_fill, card_bg);
            let dis_fg = composite_srgb_over(dis_ink, dis_bg);
            let en_fg = composite_srgb_over(en_ink, en_bg);

            assert_eq!(dis_fill, Color::TRANSPARENT, "{}", tokens.name);
            assert!(
                linear_contrast_ratio(dis_fg, dis_bg) >= MIN_BODY_CONTRAST,
                "{}: disabled picker contrast below AA: {}",
                tokens.name,
                linear_contrast_ratio(dis_fg, dis_bg)
            );
            assert!(
                linear_contrast_ratio(en_fg, en_bg) >= MIN_BODY_CONTRAST,
                "{}: enabled picker contrast below AA: {}",
                tokens.name,
                linear_contrast_ratio(en_fg, en_bg)
            );

            let dis_lum = linear_luminance(dis_fg);
            let en_lum = linear_luminance(en_fg);
            if look.is_light {
                assert!(
                    dis_lum > en_lum,
                    "{}: light-theme disabled ink ({dis_lum}) must be lighter than enabled ({en_lum})",
                    tokens.name
                );
            } else {
                assert!(
                    dis_lum < en_lum,
                    "{}: dark-theme disabled ink ({dis_lum}) must be dimmer than enabled ({en_lum})",
                    tokens.name
                );
            }
        }
    }
}
