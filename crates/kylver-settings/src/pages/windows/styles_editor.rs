// SPDX-License-Identifier: MIT

use std::borrow::Cow;

use kylver_kit::{IconName, KylverLook, to_rune_color};
use kylver_tokens::{
    BorderEdges, BorderEffect, BorderPlacement, GlowPlacement, ResolvedGlowLayer,
    ResolvedShadowLayer, ResolvedWindowStyle, WindowStyleField, WindowStyleState,
    resolve_window_style,
};
use rune::{Cursor, El, TextStyle, Tx, col, el, row, text};

use crate::controls::{
    ChoiceOption, ChoiceSpec, Range, body_font, card_surface, choice_menu_sized,
    keyed_number_stepper, panel_border, readable_body_ink, row_desc_font, row_title_font,
    scaled_font, small_medium_font, switch_control,
};
use crate::state::{ColorLayerTarget, SettingsState};

use super::styles_color_picker::{ColorTriggerSpec, color_menu_trigger};
use super::styles_editor_footer::{FooterSpec, active_theme_label, editor_footer};
use super::styles_preview::editor_preview_strip;

struct EditorCtx<'a> {
    state: &'a SettingsState,
    resolved: &'a ResolvedWindowStyle,
    linked: bool,
    overridden: &'a [WindowStyleField],
    theme_name: &'a str,
}

impl<'a> EditorCtx<'a> {
    fn look(&self) -> &'a KylverLook {
        &self.state.look
    }

    fn selected(&self) -> WindowStyleState {
        self.state.window_styles_ui.selected_state
    }
}

struct LayerHeaderSpec {
    icon: IconName,
    title: &'static str,
    switch_key: &'static str,
    enabled: bool,
    linked: bool,
}

struct FieldRowSpec {
    label: &'static str,
    field: WindowStyleField,
    control: El,
}

#[must_use]
pub(super) fn build_styles_editor(
    state: &SettingsState,
    content_width: f32,
    menu_layer: &mut Vec<El>,
) -> Vec<El> {
    let look = &state.look;
    let tokens = &state.theme_snapshot.tokens;
    let selected = state.window_styles_ui.selected_state;
    let resolved = resolve_window_style(selected, tokens);
    let theme_name = active_theme_label(state);
    let mut overridden = tokens.window_styles.overridden_fields(selected);
    match resolved.border.effect {
        BorderEffect::Solid => {}
        BorderEffect::LiquidMetal => {
            overridden.retain(|f| *f != WindowStyleField::BorderEdges);
        }
        BorderEffect::PlasmaLightning | BorderEffect::Fire => {
            overridden.retain(|f| {
                !matches!(
                    f,
                    WindowStyleField::BorderPlacement | WindowStyleField::BorderEdges
                )
            });
        }
    }
    let ctx = EditorCtx {
        state,
        resolved: &resolved,
        linked: resolved.inherited_from_at_rest,
        overridden: &overridden,
        theme_name: &theme_name,
    };

    let mut out = vec![
        editor_header_bar(look, &theme_name),
        editor_preview_strip(state, content_width),
        selected_state_header(look, selected, ctx.linked),
    ];
    if !resolved.missing_tokens.is_empty() {
        out.push(missing_tokens_warning(look, &resolved.missing_tokens));
    }

    out.push(layer_cards_row(&ctx, menu_layer));
    out.push(editor_footer(FooterSpec {
        look: ctx.look(),
        linked: ctx.linked,
        selected: ctx.selected(),
        overridden: ctx.overridden,
        theme_name: ctx.theme_name,
    }));
    out
}

fn layer_cards_row(ctx: &EditorCtx<'_>, menu_layer: &mut Vec<El>) -> El {
    let look = ctx.look();
    let border_spec = LayerCardSpec {
        header: LayerHeaderSpec {
            icon: IconName::Square,
            title: "Border",
            switch_key: "window-styles-border-enabled",
            enabled: ctx.resolved.border.enabled,
            linked: ctx.linked,
        },
        body: LayerCardBodySpec {
            card_key: "window-styles-border-card",
            prefix: "border",
            active: ctx.resolved.border.enabled,
            linked_off_msg: "At rest has no border.",
            editable_off_msg: "Turn on border to draw an outline around the window.",
        },
        on_toggle: |s, on| s.set_window_style_border_enabled(on),
    };
    let shadow_spec = LayerCardSpec {
        header: LayerHeaderSpec {
            icon: IconName::Restore,
            title: "Shadow",
            switch_key: "window-styles-shadow-enabled",
            enabled: ctx.resolved.shadow_enabled,
            linked: ctx.linked,
        },
        body: LayerCardBodySpec {
            card_key: "window-styles-shadow-card",
            prefix: "shadow",
            active: ctx.resolved.shadow_enabled && !ctx.resolved.shadows.is_empty(),
            linked_off_msg: "At rest has no shadow.",
            editable_off_msg: "Turn on shadow to separate windows from surfaces behind them.",
        },
        on_toggle: |s, on| s.set_window_style_shadow_enabled(on),
    };
    row()
        .key("window-styles-layer-cards")
        .w_full()
        .min_w(0.0)
        .gap(14.0)
        .flex_wrap()
        .items_stretch()
        .child(layer_card_with_mode(
            ctx,
            border_spec,
            || border_readonly_rows(look, &ctx.resolved.border),
            || border_editable_rows(ctx, menu_layer),
        ))
        .child(glow_card(ctx, menu_layer))
        .child(layer_card_with_mode(
            ctx,
            shadow_spec,
            || shadow_readonly_rows(look, &ctx.resolved.shadows[0]),
            || shadow_editable_rows(ctx, &ctx.resolved.shadows[0], menu_layer),
        ))
}

fn editor_header_bar(look: &KylverLook, theme_name: &str) -> El {
    let c = &look.kit.c;
    let back_btn = row()
        .key("window-styles-back-overview")
        .role("button")
        .label("Back to Windows & Workspaces overview")
        .px(6.0)
        .py(4.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(6.0))
        .hover(look.kit.alpha(c.bg_accent, 0.10))
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -1.0, c.border_focus)
        .press_on_return()
        .on_press(|s: &mut SettingsState, tx: &mut Tx| {
            s.close_window_styles_editor();
            tx.focus("windows-open-styles-editor", true);
        })
        .child(look.icon_el(IconName::ArrowLeft, 14.0, c.text_accent))
        .child(
            text("Overview")
                .font(small_medium_font(look))
                .color(c.text_accent)
                .a11y_hidden(),
        );

    let title_font = scaled_font(
        look,
        TextStyle {
            size: 20.0,
            weight: 700.0,
            ..body_font(look)
        },
    );

    row()
        .key("window-styles-header")
        .w_full()
        .min_w(0.0)
        .pt(6.0)
        .pb(16.0)
        .gap(12.0)
        .items_center()
        .flex_wrap()
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .gap(12.0)
                .items_center()
                .child(back_btn)
                .child(el().w(1.0).h(18.0).fill(panel_border(look)).a11y_hidden())
                .child(text("Window styles").font(title_font).color(c.text_strong)),
        )
        .child(
            row()
                .gap(6.0)
                .items_center()
                .child(text("Theme").font(row_desc_font(look)).color(c.text_muted))
                .child(
                    text(theme_name.to_owned())
                        .font(row_title_font(look))
                        .color(c.text_strong),
                ),
        )
}

fn selected_state_header(look: &KylverLook, selected: WindowStyleState, linked: bool) -> El {
    let c = &look.kit.c;
    let desc = if linked {
        selected.linked_description()
    } else {
        selected.description()
    };
    let heading_font = scaled_font(
        look,
        TextStyle {
            size: 17.0,
            weight: 700.0,
            ..body_font(look)
        },
    );
    let trailing = state_inheritance_control(look, selected, linked);

    row()
        .key("window-styles-state-header")
        .w_full()
        .min_w(0.0)
        .pt(20.0)
        .pb(12.0)
        .gap(12.0)
        .items_center()
        .flex_wrap()
        .child(
            col()
                .grow(1.0)
                .min_w(220.0)
                .gap(3.0)
                .child(
                    text(selected.label())
                        .font(heading_font)
                        .color(c.text_strong),
                )
                .child(
                    text(desc)
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .wrap(),
                ),
        )
        .child(trailing)
}

fn state_inheritance_control(look: &KylverLook, selected: WindowStyleState, linked: bool) -> El {
    let c = &look.kit.c;
    if !selected.can_use_at_rest() {
        return row().items_center().child(
            text("Base style")
                .font(row_desc_font(look))
                .color(c.text_muted),
        );
    }
    row()
        .gap(10.0)
        .items_center()
        .child(
            text("Use At rest style")
                .font(row_title_font(look))
                .color(c.text_strong),
        )
        .child(switch_control(
            look,
            "window-styles-use-at-rest".to_owned(),
            "Use At rest style",
            linked,
            false,
            |s, on, _| s.set_window_style_use_at_rest(on),
        ))
}

fn missing_tokens_warning(look: &KylverLook, missing: &[String]) -> El {
    let c = &look.kit.c;
    let joined = missing.join(", ");
    row()
        .key("window-styles-missing-tokens")
        .w_full()
        .mb(12.0)
        .px(14.0)
        .py(10.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.kit.alpha(look.text_warning, 0.12))
        .border(1.0, look.kit.alpha(look.text_warning, 0.35))
        .child(look.icon_el(IconName::Warning, 15.0, look.text_warning))
        .child(
            text(format!(
                "Missing theme color token ({joined}). Showing the layer default until it returns."
            ))
            .font(row_desc_font(look))
            .color(c.text_strong)
            .wrap()
            .grow(1.0),
        )
}

fn layer_body_key(prefix: &str, active: bool, linked: bool) -> String {
    let suffix = if !active {
        "off"
    } else if linked {
        "linked"
    } else {
        "edit"
    };
    format!("{prefix}-body-{suffix}")
}

fn disabled_layer_note(look: &KylverLook, msg: &'static str) -> El {
    text(msg)
        .font(row_desc_font(look))
        .color(look.kit.c.text_muted)
        .wrap()
}

struct StepperRowSpec {
    label: &'static str,
    field: WindowStyleField,
    key: String,
    a11y_label: &'static str,
    value: f64,
    range: Range,
    unit: &'static str,
}

fn stepper_field_row(
    ctx: &EditorCtx<'_>,
    spec: StepperRowSpec,
    on_change: impl Fn(&mut SettingsState, f32) + 'static,
) -> El {
    let control = keyed_number_stepper(
        ctx.look(),
        spec.key,
        spec.a11y_label.to_owned(),
        spec.value,
        spec.range,
        spec.unit,
        false,
        move |s, v, _| on_change(s, v as f32),
    );
    editable_field_row(
        ctx,
        FieldRowSpec {
            label: spec.label,
            field: spec.field,
            control,
        },
    )
}

struct LayerCardBodySpec {
    card_key: &'static str,
    prefix: &'static str,
    active: bool,
    linked_off_msg: &'static str,
    editable_off_msg: &'static str,
}

fn build_layer_card_with(
    ctx: &EditorCtx<'_>,
    header: El,
    spec: LayerCardBodySpec,
    build_active_rows: impl FnOnce() -> Vec<El>,
) -> El {
    let look = ctx.look();
    let rows = if !spec.active {
        let msg = if ctx.linked {
            spec.linked_off_msg
        } else {
            spec.editable_off_msg
        };
        vec![disabled_layer_note(look, msg)]
    } else {
        build_active_rows()
    };
    let body = col()
        .key(layer_body_key(spec.prefix, spec.active, ctx.linked))
        .w_full()
        .gap(12.0)
        .pt(14.0)
        .children(rows);
    layer_card_shell(look, spec.card_key, header, body)
}

struct ColorFieldRowSpec<'a> {
    target: ColorLayerTarget,
    field: WindowStyleField,
    color_ref: &'a kylver_tokens::StyleColorRef,
    rgba: kylver_tokens::Rgba,
}

fn color_field_row(
    ctx: &EditorCtx<'_>,
    spec: ColorFieldRowSpec<'_>,
    menu_layer: &mut Vec<El>,
) -> El {
    let control = color_menu_trigger(
        ctx.state,
        ColorTriggerSpec {
            target: spec.target,
            current_ref: spec.color_ref,
            resolved_rgba: spec.rgba,
            theme_display_name: ctx.theme_name,
        },
        menu_layer,
    );
    editable_field_row(
        ctx,
        FieldRowSpec {
            label: "Color",
            field: spec.field,
            control,
        },
    )
}

struct LayerCardSpec {
    header: LayerHeaderSpec,
    body: LayerCardBodySpec,
    on_toggle: fn(&mut SettingsState, bool),
}

fn layer_card_with_mode(
    ctx: &EditorCtx<'_>,
    spec: LayerCardSpec,
    readonly: impl FnOnce() -> Vec<El>,
    editable: impl FnOnce() -> Vec<El>,
) -> El {
    let on_toggle = spec.on_toggle;
    let header = layer_card_header(ctx.look(), spec.header, move |s, on, _| on_toggle(s, on));
    build_layer_card_with(ctx, header, spec.body, || {
        if ctx.linked { readonly() } else { editable() }
    })
}

fn px_label(v: f32) -> String {
    format!("{} px", v.round() as i32)
}

fn pct_label(v: f32) -> String {
    format!("{} %", (v * 100.0).round() as i32)
}

fn border_readonly_rows(look: &KylverLook, b: &kylver_tokens::ResolvedBorderStyle) -> Vec<El> {
    let mut rows = vec![
        readonly_value_row(look, "Effect", b.effect.label().to_owned()),
        readonly_color_row(look, "Color", &b.color_ref.display_label(), b.color),
        readonly_value_row(look, "Thickness", px_label(b.thickness)),
        readonly_value_row(look, "Opacity", pct_label(b.opacity)),
    ];
    if matches!(b.effect, BorderEffect::Solid | BorderEffect::LiquidMetal) {
        rows.push(readonly_value_row(
            look,
            "Placement",
            b.placement.label().to_owned(),
        ));
    }
    if b.effect == BorderEffect::Solid {
        rows.push(readonly_value_row(
            look,
            "Edges",
            b.edges.label().to_owned(),
        ));
    }
    rows
}

fn border_editable_rows(ctx: &EditorCtx<'_>, menu_layer: &mut Vec<El>) -> Vec<El> {
    let b = &ctx.resolved.border;
    let mut rows = vec![
        border_effect_row(ctx, b.effect, menu_layer),
        color_field_row(
            ctx,
            ColorFieldRowSpec {
                target: ColorLayerTarget::Border,
                field: WindowStyleField::BorderColor,
                color_ref: &b.color_ref,
                rgba: b.color,
            },
            menu_layer,
        ),
        stepper_field_row(
            ctx,
            StepperRowSpec {
                label: "Thickness",
                field: WindowStyleField::BorderThickness,
                key: "window-styles-border-thickness".to_owned(),
                a11y_label: "Border thickness",
                value: f64::from(b.thickness.round()),
                range: Range::new(0.0, 16.0, 1.0),
                unit: " px",
            },
            SettingsState::set_window_style_border_thickness,
        ),
        stepper_field_row(
            ctx,
            StepperRowSpec {
                label: "Opacity",
                field: WindowStyleField::BorderOpacity,
                key: "window-styles-border-opacity".to_owned(),
                a11y_label: "Border opacity",
                value: f64::from((b.opacity * 100.0).round()),
                range: Range::new(0.0, 100.0, 5.0),
                unit: " %",
            },
            SettingsState::set_window_style_border_opacity,
        ),
    ];
    match b.effect {
        BorderEffect::Solid => {
            rows.push(border_placement_row(ctx, b.placement, menu_layer));
            rows.push(border_edges_row(ctx, b.edges, menu_layer));
        }
        BorderEffect::LiquidMetal => {
            rows.push(border_placement_row(ctx, b.placement, menu_layer));
            rows.push(border_effect_note(ctx.look(), b.effect));
        }
        BorderEffect::PlasmaLightning | BorderEffect::Fire => {
            rows.push(border_effect_note(ctx.look(), b.effect));
        }
    }
    rows
}

fn border_effect_row(ctx: &EditorCtx<'_>, current: BorderEffect, menu_layer: &mut Vec<El>) -> El {
    enum_choice_row(
        ctx,
        EnumChoiceSpec {
            row_label: "Effect",
            field: WindowStyleField::BorderEffect,
            id: "window-styles-border-effect",
            title: "Border effect",
            width: 162.0,
            current,
            values: &BorderEffect::ALL,
            label: BorderEffect::label,
            on_select: SettingsState::set_window_style_border_effect,
        },
        menu_layer,
    )
}

fn border_effect_note(look: &KylverLook, effect: BorderEffect) -> El {
    let note_ink = readable_body_ink(
        look,
        look.kit.c.bg_base,
        card_surface(look),
        look.kit.c.text_muted,
    );
    let copy = match effect {
        BorderEffect::Fire => "Rising flames and glowing embers along the top edge.",
        BorderEffect::LiquidMetal => "Flowing polished metal tube along the window border.",
        BorderEffect::PlasmaLightning | BorderEffect::Solid => {
            "Swirling plasma and crackling lightning around the outside edge."
        }
    };
    text(copy)
        .font(row_desc_font(look))
        .color(note_ink)
        .w_full()
        .min_w(0.0)
        .wrap()
}

fn border_placement_row(
    ctx: &EditorCtx<'_>,
    current: BorderPlacement,
    menu_layer: &mut Vec<El>,
) -> El {
    enum_choice_row(
        ctx,
        EnumChoiceSpec {
            row_label: "Placement",
            field: WindowStyleField::BorderPlacement,
            id: "window-styles-border-placement",
            title: "Border placement",
            width: 124.0,
            current,
            values: &BorderPlacement::ALL,
            label: BorderPlacement::label,
            on_select: SettingsState::set_window_style_border_placement,
        },
        menu_layer,
    )
}

fn border_edges_row(ctx: &EditorCtx<'_>, current: BorderEdges, menu_layer: &mut Vec<El>) -> El {
    enum_choice_row(
        ctx,
        EnumChoiceSpec {
            row_label: "Edges",
            field: WindowStyleField::BorderEdges,
            id: "window-styles-border-edges",
            title: "Border edges",
            width: 136.0,
            current,
            values: &BorderEdges::ALL,
            label: BorderEdges::label,
            on_select: SettingsState::set_window_style_border_edges,
        },
        menu_layer,
    )
}

fn enum_choice_row<T: Copy + PartialEq + 'static>(
    ctx: &EditorCtx<'_>,
    spec: EnumChoiceSpec<T>,
    menu_layer: &mut Vec<El>,
) -> El {
    let label = spec.row_label;
    let field = spec.field;
    let control = enum_choice_control(ctx.state, spec, menu_layer);
    editable_field_row(
        ctx,
        FieldRowSpec {
            label,
            field,
            control,
        },
    )
}

struct EnumChoiceSpec<T: Copy + 'static> {
    row_label: &'static str,
    field: WindowStyleField,
    id: &'static str,
    title: &'static str,
    width: f32,
    current: T,
    values: &'static [T],
    label: fn(T) -> &'static str,
    on_select: fn(&mut SettingsState, T),
}

fn enum_choice_control<T: Copy + PartialEq + 'static>(
    state: &SettingsState,
    spec: EnumChoiceSpec<T>,
    menu_layer: &mut Vec<El>,
) -> El {
    let on_select = spec.on_select;
    let options = spec
        .values
        .iter()
        .copied()
        .map(|val| {
            ChoiceOption::new((spec.label)(val), val == spec.current, move |s, _| {
                on_select(s, val);
            })
        })
        .collect();
    choice_menu_sized(
        state,
        ChoiceSpec {
            id: Cow::Borrowed(spec.id),
            title: Cow::Borrowed(spec.title),
            current: (spec.label)(spec.current).to_owned(),
            disabled: false,
            options,
        },
        spec.width,
        menu_layer,
    )
}

fn glow_card(ctx: &EditorCtx<'_>, menu_layer: &mut Vec<El>) -> El {
    let active = ctx.resolved.glow_enabled && !ctx.resolved.glows.is_empty();
    let header = layer_card_header(
        ctx.look(),
        LayerHeaderSpec {
            icon: IconName::Sun,
            title: "Glow",
            switch_key: "window-styles-glow-enabled",
            enabled: ctx.resolved.glow_enabled,
            linked: ctx.linked,
        },
        |s, on, _| s.set_window_style_glow_enabled(on),
    );
    build_layer_card_with(
        ctx,
        header,
        LayerCardBodySpec {
            card_key: "window-styles-glow-card",
            prefix: "glow",
            active,
            linked_off_msg: "At rest has no glow.",
            editable_off_msg: "Turn on glow to add light around the window or along its inside edge.",
        },
        || {
            let count = ctx.resolved.glows.len();
            let idx = ctx
                .state
                .window_styles_ui
                .selected_glow_layer
                .min(count - 1);
            let g = &ctx.resolved.glows[idx];
            let layer_label = glow_layer_label(g.placement, idx, count);
            if ctx.linked {
                glow_readonly_rows(ctx.look(), g, layer_label)
            } else {
                glow_editable_rows(ctx, idx, layer_label, menu_layer)
            }
        },
    )
}

fn glow_layer_label(placement: GlowPlacement, idx: usize, count: usize) -> String {
    if count > 1 {
        format!("{} · {} of {count}", placement.label(), idx + 1)
    } else {
        placement.label().to_owned()
    }
}

fn glow_readonly_rows(look: &KylverLook, g: &ResolvedGlowLayer, layer_label: String) -> Vec<El> {
    vec![
        readonly_color_row(look, "Color", &g.color_ref.display_label(), g.color),
        readonly_value_row(look, "Layer", layer_label),
        readonly_value_row(look, "Opacity", pct_label(g.opacity)),
        readonly_value_row(look, "Blur", px_label(g.blur)),
        readonly_value_row(look, "Spread", px_label(g.spread)),
    ]
}

fn glow_editable_rows(
    ctx: &EditorCtx<'_>,
    idx: usize,
    layer_label: String,
    menu_layer: &mut Vec<El>,
) -> Vec<El> {
    let g = &ctx.resolved.glows[idx];
    let layer_ctrl = glow_layer_choice(ctx, idx, layer_label, menu_layer);
    let mut rows = vec![
        color_field_row(
            ctx,
            ColorFieldRowSpec {
                target: ColorLayerTarget::Glow(idx),
                field: WindowStyleField::GlowColor(idx),
                color_ref: &g.color_ref,
                rgba: g.color,
            },
            menu_layer,
        ),
        editable_field_row(
            ctx,
            FieldRowSpec {
                label: "Layer",
                field: WindowStyleField::GlowPlacement(idx),
                control: layer_ctrl,
            },
        ),
    ];
    rows.extend(glow_metric_rows(ctx, idx, g));
    rows
}

fn glow_metric_rows(ctx: &EditorCtx<'_>, idx: usize, g: &ResolvedGlowLayer) -> [El; 3] {
    [
        stepper_field_row(
            ctx,
            StepperRowSpec {
                label: "Opacity",
                field: WindowStyleField::GlowOpacity(idx),
                key: format!("window-styles-glow-opacity-{idx}"),
                a11y_label: "Glow opacity",
                value: f64::from((g.opacity * 100.0).round()),
                range: Range::new(0.0, 100.0, 2.0),
                unit: " %",
            },
            move |s, v| s.set_window_style_glow_opacity(idx, v),
        ),
        stepper_field_row(
            ctx,
            StepperRowSpec {
                label: "Blur",
                field: WindowStyleField::GlowBlur(idx),
                key: format!("window-styles-glow-blur-{idx}"),
                a11y_label: "Glow blur",
                value: f64::from(g.blur.round()),
                range: Range::new(0.0, 64.0, 2.0),
                unit: " px",
            },
            move |s, v| s.set_window_style_glow_blur(idx, v),
        ),
        stepper_field_row(
            ctx,
            StepperRowSpec {
                label: "Spread",
                field: WindowStyleField::GlowSpread(idx),
                key: format!("window-styles-glow-spread-{idx}"),
                a11y_label: "Glow spread",
                value: f64::from(g.spread.round()),
                range: Range::new(-16.0, 32.0, 1.0),
                unit: " px",
            },
            move |s, v| s.set_window_style_glow_spread(idx, v),
        ),
    ]
}

fn glow_layer_choice(
    ctx: &EditorCtx<'_>,
    idx: usize,
    layer_label: String,
    menu_layer: &mut Vec<El>,
) -> El {
    let count = ctx.resolved.glows.len();
    let options = if count > 1 {
        ctx.resolved
            .glows
            .iter()
            .enumerate()
            .map(|(i, gl)| {
                let lbl = glow_layer_label(gl.placement, i, count);
                ChoiceOption::new(lbl, i == idx, move |s, _| {
                    s.select_window_style_glow_layer(i);
                })
            })
            .collect()
    } else {
        let placement = ctx.resolved.glows[idx].placement;
        GlowPlacement::ALL
            .into_iter()
            .map(|p| {
                ChoiceOption::new(p.label(), p == placement, move |s, _| {
                    s.set_window_style_glow_placement(idx, p);
                })
            })
            .collect()
    };
    choice_menu_sized(
        ctx.state,
        ChoiceSpec {
            id: Cow::Borrowed("window-styles-glow-layer"),
            title: Cow::Borrowed("Glow layer"),
            current: layer_label,
            disabled: false,
            options,
        },
        142.0,
        menu_layer,
    )
}

fn shadow_readonly_rows(look: &KylverLook, sh: &ResolvedShadowLayer) -> Vec<El> {
    vec![
        readonly_color_row(look, "Color", &sh.color_ref.display_label(), sh.color),
        readonly_value_row(look, "Opacity", pct_label(sh.opacity)),
        readonly_value_row(look, "Blur", px_label(sh.blur)),
        readonly_value_row(look, "Spread", px_label(sh.spread)),
        readonly_value_row(look, "Offset X", px_label(sh.offset_x)),
        readonly_value_row(look, "Offset Y", px_label(sh.offset_y)),
    ]
}

fn shadow_editable_rows(
    ctx: &EditorCtx<'_>,
    sh: &ResolvedShadowLayer,
    menu_layer: &mut Vec<El>,
) -> Vec<El> {
    let mut rows = vec![color_field_row(
        ctx,
        ColorFieldRowSpec {
            target: ColorLayerTarget::Shadow(0),
            field: WindowStyleField::ShadowColor(0),
            color_ref: &sh.color_ref,
            rgba: sh.color,
        },
        menu_layer,
    )];
    for (spec, setter) in shadow_stepper_specs(sh) {
        rows.push(stepper_field_row(ctx, spec, setter));
    }
    rows
}

type ShadowStepperEntry = (StepperRowSpec, fn(&mut SettingsState, f32));

fn shadow_stepper_specs(sh: &ResolvedShadowLayer) -> [ShadowStepperEntry; 5] {
    [
        (
            StepperRowSpec {
                label: "Opacity",
                field: WindowStyleField::ShadowOpacity(0),
                key: "window-styles-shadow-opacity".to_owned(),
                a11y_label: "Shadow opacity",
                value: f64::from((sh.opacity * 100.0).round()),
                range: Range::new(0.0, 100.0, 1.0),
                unit: " %",
            },
            SettingsState::set_window_style_shadow_opacity,
        ),
        (
            StepperRowSpec {
                label: "Blur",
                field: WindowStyleField::ShadowBlur(0),
                key: "window-styles-shadow-blur".to_owned(),
                a11y_label: "Shadow blur",
                value: f64::from(sh.blur.round()),
                range: Range::new(0.0, 96.0, 2.0),
                unit: " px",
            },
            SettingsState::set_window_style_shadow_blur,
        ),
        (
            StepperRowSpec {
                label: "Spread",
                field: WindowStyleField::ShadowSpread(0),
                key: "window-styles-shadow-spread".to_owned(),
                a11y_label: "Shadow spread",
                value: f64::from(sh.spread.round()),
                range: Range::new(-24.0, 32.0, 1.0),
                unit: " px",
            },
            SettingsState::set_window_style_shadow_spread,
        ),
        (
            StepperRowSpec {
                label: "Offset X",
                field: WindowStyleField::ShadowOffsetX(0),
                key: "window-styles-shadow-offset-x".to_owned(),
                a11y_label: "Shadow offset X",
                value: f64::from(sh.offset_x.round()),
                range: Range::new(-48.0, 48.0, 1.0),
                unit: " px",
            },
            SettingsState::set_window_style_shadow_offset_x,
        ),
        (
            StepperRowSpec {
                label: "Offset Y",
                field: WindowStyleField::ShadowOffsetY(0),
                key: "window-styles-shadow-offset-y".to_owned(),
                a11y_label: "Shadow offset Y",
                value: f64::from(sh.offset_y.round()),
                range: Range::new(-48.0, 48.0, 1.0),
                unit: " px",
            },
            SettingsState::set_window_style_shadow_offset_y,
        ),
    ]
}

fn layer_card_header(
    look: &KylverLook,
    spec: LayerHeaderSpec,
    on_toggle: impl Fn(&mut SettingsState, bool, &mut Tx) + 'static,
) -> El {
    let c = &look.kit.c;
    let right = if spec.linked {
        text(if spec.enabled { "On" } else { "Off" })
            .font(row_desc_font(look))
            .color(c.text_muted)
    } else {
        let a11y_label = format!("Enable {}", spec.title);
        switch_control(
            look,
            spec.switch_key.to_owned(),
            &a11y_label,
            spec.enabled,
            false,
            on_toggle,
        )
    };

    row()
        .w_full()
        .pb(12.0)
        .gap(8.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], panel_border(look))
        .child(look.icon_el(spec.icon, 15.0, c.text_accent))
        .child(
            text(spec.title)
                .font(row_title_font(look))
                .color(c.text_strong)
                .grow(1.0),
        )
        .child(right)
}

fn layer_card_shell(look: &KylverLook, key: &'static str, header: El, body: El) -> El {
    col()
        .key(key)
        .grow(1.0)
        .flex_basis(280.0)
        .min_w(280.0)
        .padding(18.0)
        .radius(look.round(12.0))
        .fill(card_surface(look))
        .border(1.0, panel_border(look))
        .child(header)
        .child(body)
}

fn editable_field_row(ctx: &EditorCtx<'_>, spec: FieldRowSpec) -> El {
    let look = ctx.look();
    let c = &look.kit.c;
    let field_slug = spec.field.slug();
    let mut left = row()
        .key(format!("field-label-wrap-{field_slug}"))
        .grow(1.0)
        .min_w(72.0)
        .gap(6.0)
        .items_center()
        .child(
            text(spec.label)
                .key(format!("field-label-text-{field_slug}"))
                .font(body_font(look))
                .color(c.text_base),
        );
    if ctx.overridden.contains(&spec.field) {
        left = left.child(field_reset_button(look, &field_slug, spec.field));
    }

    row()
        .w_full()
        .min_h(36.0)
        .gap(10.0)
        .items_center()
        .child(left)
        .child(spec.control)
}

fn field_reset_button(look: &KylverLook, field_slug: &str, field: WindowStyleField) -> El {
    let c = &look.kit.c;
    el().key(format!("window-styles-reset-{field_slug}"))
        .role("button")
        .label(format!("Reset {} to theme default", field.label()))
        .size(24.0, 24.0)
        .center()
        .radius(look.round(5.0))
        .hover(look.kit.alpha(c.bg_accent, 0.14))
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -1.0, c.border_focus)
        .press_on_return()
        .on_press(move |s: &mut SettingsState| s.reset_window_style_field(field))
        .child(look.icon_el(IconName::RotateCcw, 14.0, c.text_accent))
}

fn readonly_row(look: &KylverLook, label: &'static str, trailing: El) -> El {
    row()
        .w_full()
        .min_h(34.0)
        .gap(10.0)
        .items_center()
        .child(
            text(label)
                .font(body_font(look))
                .color(look.kit.c.text_base)
                .grow(1.0),
        )
        .child(trailing)
}

fn readonly_value_row(look: &KylverLook, label: &'static str, value: String) -> El {
    let val = text(value)
        .font(row_title_font(look))
        .color(look.kit.c.text_strong);
    readonly_row(look, label, val)
}

fn readonly_color_row(
    look: &KylverLook,
    label: &'static str,
    value: &str,
    rgba: kylver_tokens::Rgba,
) -> El {
    let c = &look.kit.c;
    let swatch_val = row()
        .gap(8.0)
        .items_center()
        .child(
            el().size(16.0, 16.0)
                .radius(look.round(4.0))
                .fill(to_rune_color(rgba))
                .border(1.0, look.kit.alpha(c.text_strong, 0.25)),
        )
        .child(
            text(value.to_owned())
                .font(row_title_font(look))
                .color(c.text_strong),
        );
    readonly_row(look, label, swatch_val)
}
