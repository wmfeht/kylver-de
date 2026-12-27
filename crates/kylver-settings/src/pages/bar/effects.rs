// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_tokens::SurfaceEffectsOverride;
use rune::{Color, Cursor, El, Tx, col, el, row, text};

use crate::controls::{
    card_surface, control_border, group_card, mix_srgb, panel_border, readable_accent_ink,
    readable_body_ink, row_desc_font, row_title_font, section_heading_font, small_medium_font,
    switch_control, switch_row,
};
use crate::pages::linked;
use crate::search::{SearchMeta, SearchQuery};
use crate::state::{SettingRowLink, SettingsPage, SettingsState};

use super::options::{BAR_DECO_EFFECTS_META, BAR_GLOW_META, BAR_SHADOW_META};

pub(super) fn shadow_glow_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
    first: bool,
) -> Option<(El, El)> {
    if linked::bar_is_transparent(state) {
        return None;
    }
    let any_match = [BAR_DECO_EFFECTS_META, BAR_GLOW_META, BAR_SHADOW_META]
        .iter()
        .any(|meta| meta.matches(query));
    if !any_match {
        return None;
    }

    let inherits = linked::bar_inherits_shell_decorations(state);
    let overridden = linked::bar_decoration_override_active(state);
    let summary = linked::bar_shadow_glow_summary(state);

    let mut rows = vec![Some(bar_deco_row(state, inherits, overridden))];
    let children = effect_children(look, query, &summary, overridden);
    if !children.is_empty() {
        rows.push(Some(inherited_effects_well(look, children)));
    }

    let card = group_card(look, rows)?;
    let heading = shadow_glow_heading(look, first);
    Some((heading, card))
}

fn effect_children(
    look: &KylverLook,
    query: &SearchQuery,
    summary: &linked::BarShadowGlowSummary,
    overridden: bool,
) -> Vec<El> {
    let mut children = Vec::new();
    if BAR_GLOW_META.matches(query) {
        children.push(bar_effect_child_row(
            look,
            summary,
            BarThemeEffectRow {
                meta: BAR_GLOW_META,
                parent_on: look.effects.glow_on,
                saved: look.effects.bar_glow,
                effective: summary.glow_on,
                parent_off_desc: "Turn on Element glow in Appearance to apply glow to the bar.",
                overridden,
                patch: |on| SurfaceEffectsOverride {
                    bar_glow: Some(on),
                    ..SurfaceEffectsOverride::default()
                },
            },
        ));
    }
    if BAR_SHADOW_META.matches(query) {
        children.push(bar_effect_child_row(
            look,
            summary,
            BarThemeEffectRow {
                meta: BAR_SHADOW_META,
                parent_on: look.effects.shadow_on,
                saved: look.effects.bar_shadow,
                effective: summary.shadow_on,
                parent_off_desc: "Turn on Drop shadow in Appearance to apply shadow to the bar.",
                overridden,
                patch: |on| SurfaceEffectsOverride {
                    bar_shadow: Some(on),
                    ..SurfaceEffectsOverride::default()
                },
            },
        ));
    }
    children
}

fn shadow_glow_heading(look: &KylverLook, first: bool) -> El {
    let c = &look.kit.c;
    row()
        .w_full()
        .min_w(0.0)
        .px(4.0)
        .pt(if first { 0.0 } else { 24.0 })
        .pb(10.0)
        .gap(look.space.sm)
        .items_center()
        .child(
            text("SHADOW & GLOW")
                .font(section_heading_font(look))
                .color(c.text_muted)
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(appearance_effects_link(look))
}

fn appearance_effects_link(look: &KylverLook) -> El {
    let c = &look.kit.c;
    let ink = readable_body_ink(look, c.bg_base, Color::TRANSPARENT, c.text_accent);
    row()
        .key("bar-open-appearance")
        .role("link")
        .label("Appearance")
        .min_h(24.0)
        .px(6.0)
        .py(3.0)
        .gap(look.space.xs)
        .items_center()
        .shrink()
        .radius(look.round(6.0))
        .hover(c.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(open_appearance_effects)
        .child(
            text("Appearance")
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        )
        .child(look.icon_el(IconName::ArrowRight, 13.0, ink))
}

fn open_appearance_effects(state: &mut SettingsState, tx: &mut Tx) {
    if state.nav.link_return.as_ref().map(|r| r.origin.page) == Some(SettingsPage::Appearance) {
        let _ = state.return_to_link(tx);
        return;
    }
    state.open_setting_row_from(
        SettingRowLink {
            page: SettingsPage::Appearance,
            scroll_key: "settings-row-appearance-bar-decoration-effects",
            focus_key: "appearance-open-bar-decoration",
        },
        SettingRowLink {
            page: SettingsPage::Bar,
            scroll_key: "settings-row-bar-decoration-effects",
            focus_key: "bar-open-appearance",
        },
        tx,
    );
}

fn bar_deco_row(state: &SettingsState, inherits: bool, overridden: bool) -> El {
    let mut spec = BAR_DECO_EFFECTS_META.row_spec();
    if inherits {
        spec.description = "Effective state: On (inherited from Appearance while floating). Turning this off affects only docked bars.";
    } else if overridden {
        spec.description = "Turn off inheritance to use and edit the saved bar settings.";
    }
    switch_row(
        &state.look,
        spec,
        state.theme_snapshot.tokens.effects.bar_decoration_effects,
        |s, on, _| {
            s.patch_effects(SurfaceEffectsOverride {
                bar_decoration_effects: Some(on),
                ..SurfaceEffectsOverride::default()
            });
        },
    )
}

struct BarThemeEffectRow {
    meta: SearchMeta,
    parent_on: bool,
    saved: bool,
    effective: bool,
    parent_off_desc: &'static str,
    overridden: bool,
    patch: fn(bool) -> SurfaceEffectsOverride,
}

struct EffectCopy {
    subtext: String,
    a11y_desc: String,
    checked: bool,
    disabled: bool,
}

fn resolve_effect_copy(
    summary: &linked::BarShadowGlowSummary,
    spec: &BarThemeEffectRow,
) -> EffectCopy {
    let saved_label = linked::on_off_label(spec.saved);
    if spec.overridden {
        let eff_label = linked::on_off_label(spec.effective);
        return EffectCopy {
            subtext: format!("Saved override: {saved_label}"),
            a11y_desc: format!(
                "{}: {eff_label}. Saved override: {saved_label}. Turn off inheritance to edit.",
                summary.source
            ),
            checked: spec.effective,
            disabled: true,
        };
    }
    let desc = if spec.parent_on {
        spec.meta.description
    } else {
        spec.parent_off_desc
    };
    EffectCopy {
        subtext: desc.to_owned(),
        a11y_desc: desc.to_owned(),
        checked: spec.saved,
        disabled: !spec.parent_on,
    }
}

fn effect_well_colors(look: &KylverLook) -> (Color, Color, Color) {
    let card = card_surface(look);
    let well = if look.is_light {
        mix_srgb(card, look.fill.muted, 0.40)
    } else {
        mix_srgb(card, Color::BLACK, 0.16)
    };
    (card, well, control_border(look))
}

fn inherited_effects_well(look: &KylverLook, children: Vec<El>) -> El {
    let (_, well_bg, guide) = effect_well_colors(look);
    let divider = panel_border(look);
    let mut inner = col()
        .w_full()
        .min_w(0.0)
        .fill(well_bg)
        .border_sides([0.0, 0.0, 0.0, 1.5], guide);
    for (idx, item) in children.into_iter().enumerate() {
        let wrapped = if idx > 0 {
            col()
                .w_full()
                .min_w(0.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], divider)
                .child(item)
        } else {
            item
        };
        inner = inner.child(wrapped);
    }
    col()
        .w_full()
        .min_w(0.0)
        .pl(18.0)
        .pr(10.0)
        .pt(2.0)
        .pb(12.0)
        .child(inner)
}

fn bar_effect_child_row(
    look: &KylverLook,
    summary: &linked::BarShadowGlowSummary,
    spec: BarThemeEffectRow,
) -> El {
    let c = &look.kit.c;
    let (card_bg, well_bg, _) = effect_well_colors(look);
    let title_ink = readable_body_ink(look, card_bg, well_bg, c.text_base);
    let secondary_ink = readable_body_ink(look, card_bg, well_bg, c.text_muted);
    let resolved = resolve_effect_copy(summary, &spec);

    let copy = col()
        .grow(1.0)
        .shrink()
        .min_w(180.0)
        .gap(2.0)
        .child(
            text(spec.meta.label.to_owned())
                .key(format!("settings-row-title-{}", spec.meta.id))
                .font(row_title_font(look))
                .color(title_ink)
                .shrink()
                .min_w(0.0)
                .wrap(),
        )
        .child(
            text(resolved.subtext.clone())
                .font(row_desc_font(look))
                .color(secondary_ink)
                .wrap(),
        );

    let trailing = bar_effect_trailing(
        look,
        TrailingSpec {
            well_bg,
            secondary_ink,
            source: &summary.source,
            row: &spec,
            copy: resolved,
        },
    );

    row()
        .key(format!("settings-row-{}", spec.meta.id))
        .w_full()
        .min_w(0.0)
        .pl(16.0)
        .pr(8.0)
        .py(12.0)
        .flex_wrap()
        .gaps(8.0, look.space.lg)
        .items_center()
        .child(copy)
        .child(trailing)
}

struct TrailingSpec<'a> {
    well_bg: Color,
    secondary_ink: Color,
    source: &'a str,
    row: &'a BarThemeEffectRow,
    copy: EffectCopy,
}

fn bar_effect_trailing(look: &KylverLook, spec: TrailingSpec<'_>) -> El {
    let switch_key = format!("settings-switch-{}", spec.row.meta.id);
    if spec.row.overridden {
        let lock_ink = readable_accent_ink(
            look,
            card_surface(look),
            spec.well_bg,
            look.kit.c.text_muted,
        );
        let eff_label = linked::on_off_label(spec.row.effective);
        let source_note = format!("{}: {eff_label}", spec.source);
        return row()
            .gap(look.space.sm)
            .items_center()
            .shrink()
            .min_w(0.0)
            .child(
                row()
                    .gap(look.space.xs)
                    .items_center()
                    .shrink()
                    .min_w(0.0)
                    .child(look.icon_el(IconName::Lock, 13.0, lock_ink))
                    .child(
                        text(source_note)
                            .font(small_medium_font(look))
                            .color(spec.secondary_ink)
                            .shrink()
                            .min_w(0.0)
                            .wrap(),
                    ),
            )
            .child(locked_effect_switch(
                look,
                LockedSwitchSpec {
                    well_bg: spec.well_bg,
                    key: switch_key,
                    label: spec.row.meta.label,
                    description: spec.copy.a11y_desc,
                    effective: spec.copy.checked,
                },
            ));
    }

    let patch = spec.row.patch;
    switch_control(
        look,
        switch_key,
        spec.row.meta.label,
        spec.copy.checked,
        spec.copy.disabled,
        move |s, on, _| s.patch_effects(patch(on)),
    )
    .description(spec.copy.a11y_desc)
}

struct LockedSwitchSpec<'a> {
    well_bg: Color,
    key: String,
    label: &'a str,
    description: String,
    effective: bool,
}

fn locked_switch_colors(
    look: &KylverLook,
    well_bg: Color,
    effective: bool,
) -> (Color, Color, Color) {
    let c = &look.kit.c;
    let track_fill = mix_srgb(well_bg, look.transparency.opaque(c.bg_base), 0.35);
    let track_border = readable_accent_ink(look, card_surface(look), well_bg, c.border_strong);
    let preferred_knob = if effective { c.text_base } else { c.text_muted };
    let knob_fill = readable_accent_ink(look, well_bg, track_fill, preferred_knob);
    (track_fill, track_border, knob_fill)
}

fn locked_effect_switch(look: &KylverLook, spec: LockedSwitchSpec<'_>) -> El {
    let track_w = 46.0;
    let track_h = 24.0;
    let knob_size = 20.0;
    let inset = 2.0;
    let track_radius = look.round(24.0).min(track_h / 2.0);
    let knob_radius = look.round(20.0).min(knob_size / 2.0);
    let (track_fill, track_border, knob_fill) =
        locked_switch_colors(look, spec.well_bg, spec.effective);
    let knob_x = if spec.effective {
        track_w - inset - knob_size
    } else {
        inset
    };
    let knob = el()
        .key("thumb")
        .size(knob_size, knob_size)
        .absolute(knob_x, inset)
        .radius(knob_radius)
        .fill(knob_fill)
        .a11y_hidden();

    el().key(spec.key)
        .role("switch")
        .label(spec.label.to_owned())
        .description(spec.description)
        .checked(spec.effective)
        .size(track_w, track_h)
        .radius(track_radius)
        .fill(track_fill)
        .border(1.0, track_border)
        .focusable(false)
        .disabled(true)
        .child(knob)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn composite(fg: Color, bg: Color) -> Color {
        let a = fg.a.clamp(0.0, 1.0);
        let blend = |f: f32, b: f32| {
            let s = rune::color::srgb_encode(f.clamp(0.0, 1.0)) * a
                + rune::color::srgb_encode(b.clamp(0.0, 1.0)) * (1.0 - a);
            rune::color::srgb_decode(s)
        };
        Color {
            r: blend(fg.r, bg.r),
            g: blend(fg.g, bg.g),
            b: blend(fg.b, bg.b),
            a: 1.0,
        }
    }

    fn contrast(a: Color, b: Color) -> f32 {
        let lum = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
        let (hi, lo) = if lum(a) >= lum(b) {
            (lum(a), lum(b))
        } else {
            (lum(b), lum(a))
        };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn shadow_glow_colors_meet_wcag_contrast_across_bundled_presets() {
        for preset in kylver_tokens::bundled_presets() {
            let name = preset.name.clone();
            let look = KylverLook::from_tokens(&preset);
            let c = &look.kit.c;
            let base_bg = look.transparency.opaque(c.bg_base);
            let link_ink = readable_body_ink(&look, c.bg_base, Color::TRANSPARENT, c.text_accent);
            assert!(
                contrast(composite(link_ink, base_bg), base_bg) >= 4.5,
                "{name}: Appearance link contrast < 4.5"
            );

            let (card_bg, well_bg, _) = effect_well_colors(&look);
            let opaque_well = composite(well_bg, composite(card_bg, base_bg));
            let title_ink = readable_body_ink(&look, card_bg, well_bg, c.text_base);
            let secondary_ink = readable_body_ink(&look, card_bg, well_bg, c.text_muted);
            let lock_ink = readable_accent_ink(&look, card_bg, well_bg, c.text_muted);
            assert!(contrast(composite(title_ink, opaque_well), opaque_well) >= 4.5);
            assert!(contrast(composite(secondary_ink, opaque_well), opaque_well) >= 4.5);
            assert!(contrast(composite(lock_ink, opaque_well), opaque_well) >= 3.0);

            for effective in [false, true] {
                let (track_fill, track_border, knob_fill) =
                    locked_switch_colors(&look, well_bg, effective);
                let opaque_track = composite(track_fill, opaque_well);
                assert!(contrast(composite(track_border, opaque_well), opaque_well) >= 3.0);
                assert!(contrast(composite(knob_fill, opaque_track), opaque_track) >= 3.0);
            }
        }
    }
}
