// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_services::{ThemeCatalogEntry, ThemePaletteSummary};
use kylver_shell_core::ComponentHost;
use rune::{Color, El, SurfaceFit, col, el, row, text};

use crate::luau_renderer::{ScaledImagePool, ScaledImageStatus};
use crate::picker_common::{
    CardScrim, CardTransform, FontSpec, LARGE_IMAGE_BYTES, body_font, card_inactive_shadow,
    card_motion, card_scrim_opacity, pill_radius, resolve_radius, sanitize_local_image_path,
    themed_color,
};

pub(super) struct ThemeCardCtx<'a> {
    pub(super) look: &'a KylverLook,
    pub(super) image_pool: &'a ScaledImagePool,
    pub(super) allow_direct_fallback: &'a HashSet<String>,
    pub(super) corner_radius: f32,
    pub(super) reduce_motion: bool,
    pub(super) is_light: bool,
    pub(super) hero_w: f32,
    pub(super) hero_h: f32,
    pub(super) on_click: Box<dyn Fn(&mut ComponentHost) + 'static>,
}

struct PosterSpec {
    width: f32,
    height: f32,
    corner_radius: f32,
}

struct FooterMetrics {
    media_h: f32,
    footer_h: f32,
    pad: f32,
    gap: f32,
    name_size: f32,
    swatch_h: f32,
}

fn palette_color(pal: &ThemePaletteSummary, key: &str, is_light: bool) -> Color {
    let raw = match key {
        "background" => &pal.background,
        "dark_background" => &pal.dark_background,
        "darker_background" => &pal.darker_background,
        "lighter_background" => &pal.lighter_background,
        "foreground" => &pal.foreground,
        "accent" => &pal.accent,
        "muted" => &pal.muted,
        "red" => &pal.red,
        "orange" => &pal.orange,
        "yellow" => &pal.yellow,
        "green" => &pal.green,
        "cyan" => &pal.cyan,
        "blue" => &pal.blue,
        "magenta" => &pal.magenta,
        _ => &pal.foreground,
    };
    let fallback = if is_light {
        Color::srgba_u8(0x1f, 0x29, 0x37, 0xff)
    } else {
        Color::srgba_u8(0xc0, 0xca, 0xf5, 0xff)
    };
    themed_color(Some(raw.as_str()), fallback)
}

fn theme_monogram(name: &str) -> String {
    let mut out = String::new();
    for word in name.split_whitespace().take(2) {
        if let Some(ch) = word.chars().next() {
            out.extend(ch.to_uppercase());
        }
    }
    if out.is_empty() { "T".to_owned() } else { out }
}

fn poster_mini_bar(entry: &ThemeCatalogEntry, spec: &PosterSpec) -> El {
    let pal = &entry.palette;
    let light = entry.is_light;
    let dot_r = pill_radius(spec.corner_radius);
    let inner_w = (spec.width - 36.0).max(180.0);
    let muted = palette_color(pal, "muted", light);
    row()
        .key(format!("theme-poster-bar-chrome:{}", entry.slug))
        .size(inner_w, 14.0)
        .radius(resolve_radius(spec.corner_radius, 5.0))
        .fill(palette_color(pal, "darker_background", light))
        .px(8.0)
        .items_center()
        .justify_between()
        .child(
            row()
                .gap(4.0)
                .items_center()
                .child(
                    el().size(16.0, 5.0)
                        .radius(dot_r)
                        .fill(palette_color(pal, "accent", light)),
                )
                .child(el().size(8.0, 5.0).radius(dot_r).fill(muted).opacity(0.5))
                .child(el().size(8.0, 5.0).radius(dot_r).fill(muted).opacity(0.35)),
        )
        .child(
            row()
                .gap(4.0)
                .items_center()
                .child(
                    el().size(5.0, 5.0)
                        .radius(dot_r)
                        .fill(palette_color(pal, "green", light)),
                )
                .child(
                    el().size(18.0, 5.0)
                        .radius(dot_r)
                        .fill(palette_color(pal, "foreground", light))
                        .opacity(0.45),
                ),
        )
}

fn poster_window_dots(pal: &ThemePaletteSummary, light: bool, dot_r: f32) -> El {
    row()
        .gap(4.0)
        .items_center()
        .child(
            el().size(6.0, 6.0)
                .radius(dot_r)
                .fill(palette_color(pal, "red", light)),
        )
        .child(
            el().size(6.0, 6.0)
                .radius(dot_r)
                .fill(palette_color(pal, "yellow", light)),
        )
        .child(
            el().size(6.0, 6.0)
                .radius(dot_r)
                .fill(palette_color(pal, "green", light)),
        )
}

fn poster_window_header(pal: &ThemePaletteSummary, light: bool, dot_r: f32, width: f32) -> El {
    let muted = palette_color(pal, "muted", light);
    row()
        .w(width)
        .items_center()
        .justify_between()
        .child(poster_window_dots(pal, light, dot_r))
        .child(el().size(48.0, 4.0).radius(dot_r).fill(muted).opacity(0.45))
}

fn poster_text_preview(entry: &ThemeCatalogEntry, look: &KylverLook, dot_r: f32) -> El {
    let pal = &entry.palette;
    let light = entry.is_light;
    col()
        .gap(5.0)
        .justify_center()
        .child(
            text(entry.name.clone())
                .font(body_font(
                    look,
                    FontSpec {
                        size: 13.0,
                        weight: 600.0,
                    },
                ))
                .color(palette_color(pal, "foreground", light))
                .opacity(0.92),
        )
        .child(
            row()
                .gap(5.0)
                .items_center()
                .child(
                    el().size(34.0, 5.0)
                        .radius(dot_r)
                        .fill(palette_color(pal, "blue", light))
                        .opacity(0.85),
                )
                .child(
                    el().size(50.0, 5.0)
                        .radius(dot_r)
                        .fill(palette_color(pal, "cyan", light))
                        .opacity(0.7),
                ),
        )
        .child(
            row()
                .gap(5.0)
                .items_center()
                .child(
                    el().size(62.0, 5.0)
                        .radius(dot_r)
                        .fill(palette_color(pal, "muted", light))
                        .opacity(0.55),
                )
                .child(
                    el().size(24.0, 5.0)
                        .radius(dot_r)
                        .fill(palette_color(pal, "accent", light))
                        .opacity(0.75),
                ),
        )
}

fn poster_mini_window(entry: &ThemeCatalogEntry, look: &KylverLook, spec: &PosterSpec) -> El {
    let pal = &entry.palette;
    let light = entry.is_light;
    let dot_r = pill_radius(spec.corner_radius);
    let window_w = (spec.width * 0.66)
        .floor()
        .max(120.0)
        .min((spec.width - 36.0).max(40.0));
    let bg = palette_color(pal, "background", light);
    let accent = palette_color(pal, "accent", light);
    let monogram = el()
        .key(format!("theme-poster-monogram:{}", entry.slug))
        .size(52.0, 52.0)
        .radius(resolve_radius(spec.corner_radius, 12.0))
        .fill(accent)
        .center()
        .child(
            text(theme_monogram(&entry.name))
                .font(body_font(
                    look,
                    FontSpec {
                        size: 20.0,
                        weight: 700.0,
                    },
                ))
                .color(bg),
        );
    col()
        .key(format!("theme-poster-window:{}", entry.slug))
        .w(window_w)
        .radius(resolve_radius(spec.corner_radius, 10.0))
        .fill(palette_color(pal, "dark_background", light))
        .border(1.0, palette_color(pal, "lighter_background", light))
        .px(14.0)
        .py(10.0)
        .gap(10.0)
        .items_center()
        .child(poster_window_header(pal, light, dot_r, window_w - 28.0))
        .child(
            row()
                .gap(12.0)
                .center()
                .child(monogram)
                .child(poster_text_preview(entry, look, dot_r)),
        )
}

struct SwatchStripSpec<'a> {
    row_key: String,
    item_prefix: &'static str,
    keys: &'a [&'static str],
    width: f32,
    height: f32,
    gap: f32,
    radius: f32,
    border_alpha: u8,
}

fn render_swatch_strip(entry: &ThemeCatalogEntry, spec: SwatchStripSpec<'_>) -> El {
    let border = if entry.is_light {
        Color::srgba_u8(0, 0, 0, spec.border_alpha)
    } else {
        Color::srgba_u8(0xff, 0xff, 0xff, spec.border_alpha)
    };
    let mut strip = row().key(spec.row_key).gap(spec.gap).center();
    for (idx, key) in spec.keys.iter().enumerate() {
        strip = strip.child(
            el().key(format!("{}:{}:{}", spec.item_prefix, entry.slug, idx + 1))
                .size(spec.width, spec.height)
                .radius(spec.radius)
                .fill(palette_color(&entry.palette, key, entry.is_light))
                .border(1.0, border),
        );
    }
    strip
}

fn scaled_strip_dims(avail_w: f32, count: usize, max_w: f32, max_gap: f32) -> (f32, f32) {
    let count_f = count.max(1) as f32;
    let gaps = (count.saturating_sub(1)) as f32;
    let natural = count_f * max_w + gaps * max_gap;
    if natural <= avail_w || avail_w <= 0.0 {
        return (max_w, max_gap);
    }
    let gap = (max_gap * (avail_w / natural)).max(2.0);
    let item_w = ((avail_w - gaps * gap) / count_f).floor().max(4.0);
    (item_w, gap)
}

fn poster_ansi_bars(entry: &ThemeCatalogEntry, spec: &PosterSpec) -> El {
    const KEYS: [&str; 7] = [
        "accent", "red", "orange", "yellow", "green", "cyan", "magenta",
    ];
    let (width, gap) = scaled_strip_dims((spec.width - 36.0).max(28.0), KEYS.len(), 28.0, 8.0);
    render_swatch_strip(
        entry,
        SwatchStripSpec {
            row_key: format!("theme-poster-bars:{}", entry.slug),
            item_prefix: "theme-poster-bar",
            keys: &KEYS,
            width,
            height: 9.0,
            gap,
            radius: resolve_radius(spec.corner_radius, 4.0),
            border_alpha: 0x22,
        },
    )
}

fn render_palette_poster(entry: &ThemeCatalogEntry, look: &KylverLook, spec: &PosterSpec) -> El {
    let bg = palette_color(&entry.palette, "background", entry.is_light);
    let lighter = palette_color(&entry.palette, "lighter_background", entry.is_light);
    col()
        .key(format!("theme-poster:{}", entry.slug))
        .size(spec.width, spec.height)
        .pt(12.0)
        .pr(18.0)
        .pb(14.0)
        .pl(18.0)
        .items_center()
        .justify_between()
        .linear_gradient(135.0_f32.to_radians(), [(0.0, bg), (1.0, lighter)])
        .child(poster_mini_bar(entry, spec))
        .child(poster_mini_window(entry, look, spec))
        .child(poster_ansi_bars(entry, spec))
}

fn resolve_preview_source<'a>(
    entry: &'a ThemeCatalogEntry,
    allow_direct_fallback: &HashSet<String>,
) -> Option<&'a str> {
    if let Some(thumb) = sanitize_local_image_path(entry.thumbnail_path.as_deref()) {
        return Some(thumb);
    }
    let preview = sanitize_local_image_path(entry.preview_path.as_deref())?;
    let small_enough = entry
        .preview_file_size
        .is_none_or(|size| size <= LARGE_IMAGE_BYTES);
    (small_enough || allow_direct_fallback.contains(preview)).then_some(preview)
}

struct TagPillSpec {
    key: String,
    label: &'static str,
    fg: Color,
    radius: f32,
}

fn render_card_badges(
    entry: &ThemeCatalogEntry,
    look: &KylverLook,
    corner_radius: f32,
) -> Option<El> {
    if !entry.is_light && !entry.is_user {
        return None;
    }
    let radius = pill_radius(corner_radius);
    let mut tags = row()
        .key(format!("theme-tags:{}", entry.slug))
        .absolute(12.0, 12.0)
        .gap(6.0)
        .items_center();
    if entry.is_light {
        tags = tags.child(tag_pill(
            TagPillSpec {
                key: format!("theme-tag-light:{}", entry.slug),
                label: "Light",
                fg: look.text_strong,
                radius,
            },
            look,
        ));
    }
    if entry.is_user {
        tags = tags.child(tag_pill(
            TagPillSpec {
                key: format!("theme-tag-custom:{}", entry.slug),
                label: "Custom",
                fg: look.kit.c.text_accent,
                radius,
            },
            look,
        ));
    }
    Some(tags)
}

fn tag_pill(spec: TagPillSpec, look: &KylverLook) -> El {
    el().key(spec.key)
        .px(8.0)
        .py(3.0)
        .radius(spec.radius)
        .fill(look.fill.panel_scrim)
        .border(1.0, look.border_base)
        .child(
            text(spec.label)
                .font(body_font(
                    look,
                    FontSpec {
                        size: 10.0,
                        weight: 600.0,
                    },
                ))
                .color(spec.fg),
        )
}

fn footer_metrics(hero_h: f32, font_scale: f32) -> FooterMetrics {
    let name_size = 15.0;
    let swatch_h = 9.0;
    let pad = 10.0;
    let gap = 8.0;
    let name_h = (name_size * font_scale * 1.25).ceil();
    let min_footer = (2.0 * pad + name_h + gap + swatch_h).max(60.0);
    let media_h = (hero_h * 0.76).floor().min(hero_h - min_footer).max(1.0);
    FooterMetrics {
        media_h,
        footer_h: hero_h - media_h,
        pad,
        gap,
        name_size,
        swatch_h,
    }
}

fn render_card_media(
    entry: &ThemeCatalogEntry,
    transform: CardTransform,
    ctx: &ThemeCardCtx<'_>,
    media_h: f32,
) -> El {
    let poster_spec = PosterSpec {
        width: ctx.hero_w,
        height: media_h,
        corner_radius: ctx.corner_radius,
    };
    let (decode_w, decode_h) = if transform.is_active {
        (ctx.hero_w, media_h)
    } else {
        ((ctx.hero_w * 0.55).floor(), (media_h * 0.55).floor())
    };
    let content = match resolve_preview_source(entry, ctx.allow_direct_fallback) {
        Some(source) => match ctx
            .image_pool
            .get_or_load(source, Some(decode_w), Some(decode_h))
        {
            ScaledImageStatus::Ready(cached) => el()
                .key(format!("theme-img:{}", entry.slug))
                .size(ctx.hero_w, media_h)
                .pixels_fit(&cached.to_rune_pixels(), SurfaceFit::Fill),
            ScaledImageStatus::Failed => render_palette_poster(entry, ctx.look, &poster_spec),
        },
        None => render_palette_poster(entry, ctx.look, &poster_spec),
    };
    let vignette_h = (media_h * 0.42).floor();
    let mut media = el()
        .key(format!("theme-media:{}", entry.slug))
        .size(ctx.hero_w, media_h)
        .clip_rounded(0.0)
        .child(content)
        .child(
            el().key(format!("theme-vignette:{}", entry.slug))
                .absolute(0.0, media_h - vignette_h)
                .size(ctx.hero_w, vignette_h)
                .linear_gradient(
                    180.0_f32.to_radians(),
                    [
                        (0.0, Color::srgba_u8(0, 0, 0, 0)),
                        (1.0, Color::srgba_u8(0, 0, 0, 0x66)),
                    ],
                ),
        );
    if let Some(badges) = render_card_badges(entry, ctx.look, ctx.corner_radius) {
        media = media.child(badges);
    }
    media
}

fn render_footer_swatches(entry: &ThemeCatalogEntry, ctx: &ThemeCardCtx<'_>, swatch_h: f32) -> El {
    const KEYS: [&str; 9] = [
        "background",
        "lighter_background",
        "foreground",
        "accent",
        "red",
        "yellow",
        "green",
        "cyan",
        "magenta",
    ];
    let (width, gap) = scaled_strip_dims((ctx.hero_w - 36.0).max(36.0), KEYS.len(), 22.0, 6.0);
    render_swatch_strip(
        entry,
        SwatchStripSpec {
            row_key: format!("theme-swatches:{}", entry.slug),
            item_prefix: "theme-swatch",
            keys: &KEYS,
            width,
            height: swatch_h,
            gap,
            radius: resolve_radius(ctx.corner_radius, 4.0),
            border_alpha: 0x28,
        },
    )
}

fn render_card_footer(entry: &ThemeCatalogEntry, ctx: &ThemeCardCtx<'_>, m: &FooterMetrics) -> El {
    let light = entry.is_light;
    let footer_bg = palette_color(&entry.palette, "background", light);
    let footer_fg = palette_color(&entry.palette, "foreground", light);
    let check_color = palette_color(&entry.palette, "accent", light);
    let mut name_row = row()
        .key(format!("theme-name-row:{}", entry.slug))
        .w(ctx.hero_w - 36.0)
        .gap(8.0)
        .items_center()
        .justify_between()
        .child(
            text(entry.name.clone())
                .key(format!("theme-name:{}", entry.slug))
                .grow(1.0)
                .min_w(0.0)
                .font(body_font(
                    ctx.look,
                    FontSpec {
                        size: m.name_size,
                        weight: 600.0,
                    },
                ))
                .color(footer_fg)
                .ellipsis("\u{2026}"),
        );
    if entry.is_active {
        name_row = name_row.child(
            el().key(format!("theme-active-badge:{}", entry.slug))
                .center()
                .child(icon_el(IconName::Check, 16.0, check_color)),
        );
    }
    col()
        .key(format!("theme-footer:{}", entry.slug))
        .size(ctx.hero_w, m.footer_h)
        .px(18.0)
        .py(m.pad)
        .gap(m.gap)
        .justify_center()
        .fill(footer_bg)
        .child(name_row)
        .child(render_footer_swatches(entry, ctx, m.swatch_h))
}

pub(super) fn render_theme_card(
    entry: &ThemeCatalogEntry,
    transform: CardTransform,
    ctx: ThemeCardCtx<'_>,
) -> El {
    let m = footer_metrics(ctx.hero_h, ctx.look.font_scale());
    let card_radius = resolve_radius(ctx.corner_radius, 14.0);
    let footer_bg = palette_color(&entry.palette, "background", entry.is_light);
    let spring = card_motion(ctx.reduce_motion);

    let body = col()
        .key(format!("theme-card-body:{}", entry.slug))
        .size(ctx.hero_w, ctx.hero_h)
        .child(render_card_media(entry, transform, &ctx, m.media_h))
        .child(render_card_footer(entry, &ctx, &m));
    let scrim = el()
        .key(format!("theme-card-scrim:{}", entry.slug))
        .absolute(0.0, 0.0)
        .size(ctx.hero_w, ctx.hero_h)
        .radius(card_radius)
        .fill(Color::srgba_u8(0, 0, 0, 0xff))
        .opacity(card_scrim_opacity(CardScrim {
            abs_delta: transform.abs_delta,
            is_light: ctx.is_light,
        }))
        .motion(spring);
    let (border_w, border_c) = if transform.is_active {
        (2.0, ctx.look.kit.c.border_focus)
    } else {
        (1.0, ctx.look.border_base)
    };
    let border = el()
        .key(format!("theme-card-border:{}", entry.slug))
        .absolute(0.0, 0.0)
        .size(ctx.hero_w, ctx.hero_h)
        .radius(card_radius)
        .border(border_w, border_c)
        .paint_order(20);
    let label = if transform.is_active {
        format!("Apply {}, selected", entry.name)
    } else {
        format!("Select {}, not selected", entry.name)
    };
    let mut card = el()
        .key(format!("theme-card:{}", entry.slug))
        .label(label)
        .absolute(transform.x, transform.y)
        .size(ctx.hero_w, ctx.hero_h)
        .radius(card_radius)
        .fill(footer_bg)
        .clip_rounded(card_radius)
        .offset(transform.translate_x, transform.translate_y)
        .scale(transform.scale)
        .opacity(transform.opacity)
        .paint_order(transform.z_index as i16)
        .press_scale(0.985)
        .motion(spring)
        .on_press(ctx.on_click)
        .child(body)
        .child(scrim)
        .child(border);
    if let Some(shadow) = card_inactive_shadow(transform.is_active) {
        card = card.box_shadow(shadow);
    }
    card
}
