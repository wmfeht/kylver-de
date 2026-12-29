// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook, to_rune_color};
use kylver_tokens::{
    BorderEffect, BorderPlacement, GlowPlacement, ResolvedWindowStyle, SemanticTokens,
    WindowStyleState, resolve_window_style,
};
use rune::{Color, Cursor, El, Shadow, TextStyle, col, el, row, text};

use super::styles_fire_preview::{FirePreviewSpec, apply_fire_preview_border};
use super::styles_liquid_metal_preview::{
    LiquidMetalPreviewSpec, apply_liquid_metal_preview_border,
};
use super::styles_plasma_preview::{PlasmaPreviewSpec, apply_plasma_preview_border};

use crate::controls::{
    body_font, card_surface, mono_font, panel_border, row_desc_font, row_title_font, scaled_font,
    section_heading_font,
};
use crate::state::SettingsState;

const MINI_WIN_W: f32 = 184.0;
const MINI_WIN_H: f32 = 96.0;

struct EditorTabSpec {
    style_state: WindowStyleState,
    selected: bool,
    status: &'static str,
    compact: bool,
}

struct PreviewBorderCtx<'a> {
    radius: f32,
    is_light: bool,
    style: &'a ResolvedWindowStyle,
    key_prefix: &'a str,
}

#[must_use]
pub(super) fn overview_styles_section(state: &SettingsState, content_width: f32) -> El {
    let look = &state.look;
    let tokens = &state.theme_snapshot.tokens;
    let tiles = WindowStyleState::ALL
        .into_iter()
        .map(|st| overview_preview_tile(look, tokens, st, content_width));
    let content = row()
        .w_full()
        .min_w(0.0)
        .px(20.0)
        .pt(26.0)
        .pb(20.0)
        .gap(16.0)
        .flex_wrap()
        .justify_around()
        .items_start()
        .children(tiles);

    col()
        .key("windows-styles-section")
        .w_full()
        .min_w(0.0)
        .child(overview_heading_row(look))
        .child(preview_stage_container(
            look,
            "windows-styles-overview-stage",
            content,
        ))
}

fn overview_heading_row(look: &KylverLook) -> El {
    let c = &look.kit.c;
    row()
        .w_full()
        .min_w(0.0)
        .pt(24.0)
        .pb(12.0)
        .items_center()
        .gap(12.0)
        .child(
            text("WINDOW STYLES")
                .font(section_heading_font(look))
                .color(c.text_muted)
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            row()
                .key("windows-open-styles-editor")
                .role("button")
                .label("Edit borders, glow and shadows")
                .px(8.0)
                .py(4.0)
                .gap(4.0)
                .items_center()
                .radius(look.round(6.0))
                .hover(look.kit.alpha(c.bg_accent, 0.10))
                .press(c.pressed)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .focus_ring(2.0, -1.0, c.border_focus)
                .press_on_return()
                .on_press(|s: &mut SettingsState| {
                    s.open_window_styles_editor(WindowStyleState::Dragging);
                })
                .child(
                    text("Edit borders, glow and shadows")
                        .font(row_title_font(look))
                        .color(c.text_accent)
                        .a11y_hidden(),
                )
                .child(look.icon_el(IconName::ChevronRight, 14.0, c.text_accent)),
        )
}

#[must_use]
pub(super) fn editor_preview_strip(state: &SettingsState, content_width: f32) -> El {
    let look = &state.look;
    let tokens = &state.theme_snapshot.tokens;
    let selected = state.window_styles_ui.selected_state;
    let compact = content_width < 880.0;
    let tiles = WindowStyleState::ALL.into_iter().map(|st| {
        let spec = EditorTabSpec {
            style_state: st,
            selected: st == selected,
            status: state_status_label(tokens, st),
            compact,
        };
        editor_state_tab(look, tokens, spec)
    });
    let content = row().w_full().min_w(0.0).flex_wrap().children(tiles);
    preview_stage_container(look, "window-styles-preview-strip", content)
}

fn preview_stage_container(look: &KylverLook, key: &'static str, content: El) -> El {
    let stage_dots = dotted_stage_pixels(look);
    el().key(key)
        .w_full()
        .min_w(0.0)
        .min_h(224.0)
        .clip_rounded(look.round(12.0))
        .fill(stage_bg(look))
        .border(1.0, panel_border(look))
        .child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .pixels_fit(&stage_dots, rune::SurfaceFit::Fill)
                .a11y_hidden(),
        )
        .child(content)
}

fn overview_preview_tile(
    look: &KylverLook,
    tokens: &SemanticTokens,
    style_state: WindowStyleState,
    content_width: f32,
) -> El {
    let c = &look.kit.c;
    let resolved = resolve_window_style(style_state, tokens);
    let subtitle = resolved.overview_subtitle();
    let tile_w = if content_width >= 940.0 { 228.0 } else { 220.0 };

    col()
        .key(format!("windows-style-card-{}", style_state.as_str()))
        .role("button")
        .label(format!(
            "Edit {} window style: {subtitle}",
            style_state.label()
        ))
        .w(tile_w)
        .min_w(218.0)
        .px(12.0)
        .py(10.0)
        .gap(24.0)
        .items_center()
        .radius(look.round(10.0))
        .hover(look.kit.alpha(c.bg_accent, 0.06))
        .press(look.kit.alpha(c.bg_accent, 0.12))
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press(move |s: &mut SettingsState| {
            s.open_window_styles_editor(style_state);
        })
        .child(mini_terminal_window(
            look,
            tokens,
            &resolved,
            &format!("overview-preview-{}", style_state.as_str()),
        ))
        .child(
            col()
                .items_center()
                .gap(3.0)
                .child(
                    text(style_state.label())
                        .font(row_title_font(look))
                        .color(c.text_strong)
                        .a11y_hidden(),
                )
                .child(
                    text(subtitle)
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .a11y_hidden(),
                ),
        )
}

fn editor_state_tab(look: &KylverLook, tokens: &SemanticTokens, spec: EditorTabSpec) -> El {
    let c = &look.kit.c;
    let resolved = resolve_window_style(spec.style_state, tokens);
    let footer = editor_tab_footer(look, &spec);
    let style_state = spec.style_state;

    let mut tile = col()
        .key(format!("window-styles-tab-{}", style_state.as_str()))
        .role("button")
        .label(format!("{} ({})", style_state.label(), spec.status))
        .checked(spec.selected)
        .min_w(224.0)
        .hover(look.kit.alpha(c.bg_accent, 0.06))
        .press(look.kit.alpha(c.bg_accent, 0.12))
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press(move |s: &mut SettingsState| {
            s.select_window_style_state(style_state);
        })
        .child(
            el().w_full()
                .px(18.0)
                .pt(28.0)
                .pb(24.0)
                .center()
                .child(mini_terminal_window(
                    look,
                    tokens,
                    &resolved,
                    &format!("editor-preview-{}", style_state.as_str()),
                )),
        )
        .child(footer);

    if spec.compact {
        tile = tile.grow(1.0);
    } else {
        tile = tile.grow(1.0).flex_basis(228.0);
    }
    tile
}

fn editor_tab_footer(look: &KylverLook, spec: &EditorTabSpec) -> El {
    let c = &look.kit.c;
    let title_color = if spec.selected {
        c.text_accent
    } else {
        c.text_strong
    };
    let mut title_row = row().gap(6.0).items_center().child(
        text(spec.style_state.label())
            .font(row_title_font(look))
            .color(title_color)
            .a11y_hidden(),
    );
    if spec.selected {
        title_row = title_row.child(look.icon_el(IconName::Check, 13.0, c.text_accent));
    }
    let (underline_h, underline_color) = if spec.selected {
        (3.0, c.border_active)
    } else {
        (0.0, Color::TRANSPARENT)
    };
    col()
        .w_full()
        .px(12.0)
        .pt(10.0)
        .pb(14.0)
        .gap(4.0)
        .items_center()
        .border_sides([0.0, 0.0, underline_h, 0.0], underline_color)
        .child(title_row)
        .child(
            text(spec.status)
                .font(row_desc_font(look))
                .color(c.text_muted)
                .a11y_hidden(),
        )
}

#[must_use]
pub(super) fn mini_terminal_window(
    look: &KylverLook,
    tokens: &SemanticTokens,
    style: &ResolvedWindowStyle,
    key_prefix: &str,
) -> El {
    let radius = tokens.scaled_radius(tokens.base_radius * 2.0).min(16.0);
    let win_bg = terminal_body_bg(tokens);
    let content = col()
        .w_full()
        .h_full()
        .clip_rounded(radius)
        .child(mini_terminal_titlebar(look, tokens))
        .child(mini_terminal_body(look, tokens, win_bg));
    let mut frame = el()
        .key(format!("{key_prefix}-frame"))
        .size(MINI_WIN_W, MINI_WIN_H)
        .radius(radius)
        .fill(win_bg)
        .child(content);
    let ctx = PreviewBorderCtx {
        radius,
        is_light: look.is_light,
        style,
        key_prefix,
    };
    if let Some(inner_glow) = preview_inner_glow_overlay(radius, style, key_prefix) {
        frame = frame.child(inner_glow);
    }
    if style.border.is_visible() && style.border.effect == BorderEffect::Fire {
        let wrapper =
            apply_outer_preview_effects(el().size(MINI_WIN_W, MINI_WIN_H).radius(radius), style);
        return apply_fire_preview_border(
            wrapper,
            frame,
            FirePreviewSpec {
                win_size: (MINI_WIN_W, MINI_WIN_H),
                radius,
                border: &style.border,
                is_light: look.is_light,
            },
        );
    }
    let frame = apply_outer_preview_effects(frame, style);
    apply_preview_border(frame, &ctx)
}

fn terminal_body_bg(tokens: &SemanticTokens) -> Color {
    let base_col = to_rune_color(tokens.surface.base);
    if tokens.is_light {
        base_col
    } else {
        Color {
            r: (base_col.r * 0.72).clamp(0.0, 1.0),
            g: (base_col.g * 0.72).clamp(0.0, 1.0),
            b: (base_col.b * 0.75).clamp(0.0, 1.0),
            a: 1.0,
        }
    }
}

fn mini_terminal_titlebar(look: &KylverLook, tokens: &SemanticTokens) -> El {
    let ink_strong = to_rune_color(tokens.text.strong);
    let ink_base = to_rune_color(tokens.text.base);
    let title_font = scaled_font(
        look,
        TextStyle {
            size: 11.5,
            line_height: 15.0,
            weight: 600.0,
            ..body_font(look)
        },
    );
    row()
        .w_full()
        .h(28.0)
        .px(10.0)
        .gap(6.0)
        .items_center()
        .fill(to_rune_color(tokens.surface.raised))
        .border_sides([0.0, 0.0, 1.0, 0.0], to_rune_color(tokens.border.subtle))
        .child(look.icon_el(IconName::Terminal, 11.0, ink_base))
        .child(
            text("Terminal")
                .font(title_font)
                .color(ink_strong)
                .grow(1.0)
                .a11y_hidden(),
        )
        .child(look.icon_el(IconName::Close, 10.0, ink_base))
}

fn mini_terminal_body(look: &KylverLook, tokens: &SemanticTokens, win_bg: Color) -> El {
    let ink_strong = to_rune_color(tokens.text.strong);
    let ink_base = to_rune_color(tokens.text.base);
    let ink_muted = to_rune_color(tokens.text.muted);
    let ink_accent = to_rune_color(tokens.text.accent);
    let ink_success = to_rune_color(tokens.text.success);
    let term_mono = scaled_font(
        look,
        TextStyle {
            size: 10.5,
            line_height: 15.0,
            ..mono_font(look)
        },
    );
    col()
        .w_full()
        .grow(1.0)
        .px(10.0)
        .py(8.0)
        .gap(3.0)
        .fill(win_bg)
        .child(
            row()
                .gap(5.0)
                .items_center()
                .child(
                    text("~/studio")
                        .font(term_mono)
                        .color(ink_success)
                        .a11y_hidden(),
                )
                .child(text("$").font(term_mono).color(ink_muted).a11y_hidden())
                .child(text("ls").font(term_mono).color(ink_strong).a11y_hidden()),
        )
        .child(
            row()
                .gap(8.0)
                .items_center()
                .child(
                    text("assets")
                        .font(term_mono)
                        .color(ink_accent)
                        .a11y_hidden(),
                )
                .child(text("src").font(term_mono).color(ink_accent).a11y_hidden())
                .child(
                    text("notes.md")
                        .font(term_mono)
                        .color(ink_base)
                        .a11y_hidden(),
                ),
        )
        .child(
            row()
                .gap(5.0)
                .items_center()
                .child(text("$").font(term_mono).color(ink_muted).a11y_hidden())
                .child(el().size(6.0, 11.0).fill(ink_strong)),
        )
}

fn apply_outer_preview_effects(mut target: El, style: &ResolvedWindowStyle) -> El {
    let shadows = style
        .shadow_enabled
        .then_some(style.shadows.as_slice())
        .into_iter()
        .flatten()
        .filter(|s| s.opacity > 1e-4)
        .map(|s| Shadow {
            x: s.offset_x,
            y: s.offset_y,
            blur: s.blur,
            spread: s.spread,
            color: to_rune_color(s.effective_rgba()),
            inset: false,
        });
    let outer_glows = style
        .glow_enabled
        .then_some(style.glows.as_slice())
        .into_iter()
        .flatten()
        .filter(|g| g.opacity > 1e-4 && g.placement == GlowPlacement::Outer)
        .map(|g| Shadow {
            x: 0.0,
            y: 0.0,
            blur: g.blur,
            spread: g.spread,
            color: to_rune_color(g.effective_rgba()),
            inset: false,
        });
    for shadow in shadows.chain(outer_glows) {
        target = target.box_shadow(shadow);
    }
    target
}

fn preview_inner_glow_overlay(
    radius: f32,
    style: &ResolvedWindowStyle,
    key_prefix: &str,
) -> Option<El> {
    if !style.glow_enabled {
        return None;
    }
    let mut inner_glows = style
        .glows
        .iter()
        .filter(|g| g.opacity > 1e-4 && g.placement == GlowPlacement::Inner)
        .map(|g| Shadow {
            x: 0.0,
            y: 0.0,
            blur: g.blur,
            spread: g.spread,
            color: to_rune_color(g.effective_rgba()),
            inset: true,
        })
        .peekable();
    inner_glows.peek()?;
    let mut overlay = el()
        .key(format!("{key_prefix}-inner-glow"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(radius)
        .a11y_hidden();
    for shadow in inner_glows {
        overlay = overlay.box_shadow(shadow);
    }
    Some(overlay)
}

fn apply_preview_border(frame: El, ctx: &PreviewBorderCtx<'_>) -> El {
    if !ctx.style.border.is_visible() {
        return frame;
    }
    match ctx.style.border.effect {
        BorderEffect::PlasmaLightning => apply_plasma_preview_border(
            frame,
            PlasmaPreviewSpec {
                win_size: (MINI_WIN_W, MINI_WIN_H),
                radius: ctx.radius,
                border: &ctx.style.border,
                is_light: ctx.is_light,
            },
        ),
        BorderEffect::LiquidMetal => apply_liquid_metal_preview_border(
            frame,
            LiquidMetalPreviewSpec {
                win_size: (MINI_WIN_W, MINI_WIN_H),
                radius: ctx.radius,
                border: &ctx.style.border,
                is_light: ctx.is_light,
            },
        ),
        BorderEffect::Solid => {
            match preview_border_overlay(ctx.radius, ctx.style, ctx.key_prefix) {
                Some(border) => frame.child(border),
                None => frame,
            }
        }
        BorderEffect::Fire => frame,
    }
}

fn grow_preview_corner_radius(inner_r: f32, expansion: f32) -> f32 {
    if inner_r > 0.0 {
        (inner_r + expansion).max(0.0)
    } else {
        0.0
    }
}

fn preview_border_overlay(
    radius: f32,
    style: &ResolvedWindowStyle,
    key_prefix: &str,
) -> Option<El> {
    if !style.border.is_visible() {
        return None;
    }
    let border_color = to_rune_color(style.border.effective_rgba());
    let widths = style.border.edges.widths(style.border.thickness);
    let [t, r, b, l] = widths;
    let factor = match style.border.placement {
        BorderPlacement::Outside => 1.0,
        BorderPlacement::Center => 0.5,
        BorderPlacement::Inside => 0.0,
    };
    let ex_t = t * factor;
    let ex_r = r * factor;
    let ex_b = b * factor;
    let ex_l = l * factor;
    let outer_radii = [
        grow_preview_corner_radius(radius, ex_t.max(ex_l)),
        grow_preview_corner_radius(radius, ex_t.max(ex_r)),
        grow_preview_corner_radius(radius, ex_b.max(ex_r)),
        grow_preview_corner_radius(radius, ex_b.max(ex_l)),
    ];
    // Rune pins `(left, top, right, bottom)`; rendering as a sibling after content
    // keeps Inside/Center borders visible over opaque titlebar/body fills and matches
    // `kylver-ssd`'s concentric ring expansion for single-edge and all-edge borders.
    Some(
        el().key(format!("{key_prefix}-border"))
            .pin(Some(-ex_l), Some(-ex_t), Some(-ex_r), Some(-ex_b))
            .corners(outer_radii)
            .border_sides(widths, border_color)
            .a11y_hidden(),
    )
}

fn state_status_label(tokens: &SemanticTokens, state: WindowStyleState) -> &'static str {
    if tokens.window_styles.is_using_at_rest(state) {
        "Uses At rest"
    } else if tokens.window_styles.has_state_overrides(state) {
        "Modified"
    } else {
        "Theme"
    }
}

fn stage_bg(look: &KylverLook) -> Color {
    let base = card_surface(look);
    if look.is_light {
        Color {
            r: (base.r - 0.04).clamp(0.0, 1.0),
            g: (base.g - 0.04).clamp(0.0, 1.0),
            b: (base.b - 0.04).clamp(0.0, 1.0),
            a: 1.0,
        }
    } else {
        Color {
            r: (base.r * 0.52).clamp(0.0, 1.0),
            g: (base.g * 0.54).clamp(0.0, 1.0),
            b: (base.b * 0.58).clamp(0.0, 1.0),
            a: 1.0,
        }
    }
}

fn dotted_stage_pixels(look: &KylverLook) -> rune::Pixels {
    const W: u32 = 560;
    const H: u32 = 112;
    const STEP: u32 = 8;
    let dot_rgb = if look.is_light {
        (0_u8, 0_u8, 0_u8, 22_u8)
    } else {
        (165_u8, 195_u8, 215_u8, 28_u8)
    };
    let mut data = vec![0_u8; (W * H * 4) as usize];
    for y in (4..H).step_by(STEP as usize) {
        for x in (4..W).step_by(STEP as usize) {
            let idx = ((y * W + x) * 4) as usize;
            data[idx] = dot_rgb.0;
            data[idx + 1] = dot_rgb.1;
            data[idx + 2] = dot_rgb.2;
            data[idx + 3] = dot_rgb.3;
        }
    }
    rune::Pixels::from_rgba(W, H, data)
}
