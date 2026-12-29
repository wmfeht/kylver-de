// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use kylver_services::WallpaperCatalogEntry;
use kylver_shell_core::ComponentHost;
use rune::{Color, El, SurfaceFit, el, text};

use super::state::WallpaperPickerState;
use crate::luau_renderer::{ScaledImagePool, ScaledImageStatus};
use crate::picker_common::{
    CardScrim, CardTransform, FontSpec, LARGE_IMAGE_BYTES, body_font, card_inactive_shadow,
    card_motion, card_scrim_opacity, pill_radius, resolve_radius, sanitize_local_image_path,
};

pub(super) struct WallpaperCardCtx<'a> {
    pub(super) look: &'a KylverLook,
    pub(super) image_pool: &'a ScaledImagePool,
    pub(super) corner_radius: f32,
    pub(super) reduce_motion: bool,
    pub(super) is_light: bool,
    pub(super) hero_w: f32,
    pub(super) hero_h: f32,
    pub(super) on_click: Box<dyn Fn(&mut ComponentHost) + 'static>,
}

pub(super) struct CardDescription<'a> {
    pub(super) entry: &'a WallpaperCatalogEntry,
    pub(super) index: usize,
    pub(super) count: usize,
    pub(super) selected: bool,
    pub(super) applied: bool,
}

pub(super) fn entry_description(desc: CardDescription<'_>) -> String {
    let entry = desc.entry;
    let name = if !entry.label.is_empty() {
        entry.label.as_str()
    } else if !entry.filename.is_empty() {
        entry.filename.as_str()
    } else {
        entry.path.rsplit('/').next().unwrap_or(&entry.path)
    };
    let sel_label = if desc.selected {
        "selected"
    } else {
        "not selected"
    };
    let applied_label = if desc.applied { ", applied" } else { "" };
    let hdr_label = if entry.is_hdr { ", HDR" } else { "" };
    format!(
        "{name}, {} of {}, {sel_label}{applied_label}{hdr_label}",
        desc.index + 1,
        desc.count
    )
}

pub(super) fn resolve_image_source<'a>(
    state: &WallpaperPickerState,
    entry: &'a WallpaperCatalogEntry,
) -> Option<&'a str> {
    if let Some(thumb) = sanitize_local_image_path(entry.thumbnail_path.as_deref()) {
        return Some(thumb);
    }
    if entry.is_video {
        return None;
    }
    let path = sanitize_local_image_path(Some(&entry.path))?;
    let small_enough = entry.file_size.is_none_or(|s| s <= LARGE_IMAGE_BYTES);
    (small_enough || state.allow_direct_fallback.contains(path)).then_some(path)
}

fn render_card_media(
    state: &WallpaperPickerState,
    entry: &WallpaperCatalogEntry,
    transform: CardTransform,
    ctx: &WallpaperCardCtx<'_>,
) -> El {
    let card_radius = resolve_radius(ctx.corner_radius, 14.0);
    let (decode_w, decode_h) = if transform.is_active {
        (ctx.hero_w, ctx.hero_h)
    } else {
        ((ctx.hero_w * 0.55).floor(), (ctx.hero_h * 0.55).floor())
    };
    let placeholder = || {
        el().key(format!("wp-placeholder:{}", entry.path))
            .size(ctx.hero_w, ctx.hero_h)
            .radius(card_radius)
            .fill(ctx.look.bg_raised)
    };
    let Some(source) = resolve_image_source(state, entry) else {
        return placeholder();
    };
    match ctx
        .image_pool
        .get_or_load(source, Some(decode_w), Some(decode_h))
    {
        ScaledImageStatus::Ready(cached) => el()
            .key(format!("wp-img:{}", entry.path))
            .size(ctx.hero_w, ctx.hero_h)
            .radius(card_radius)
            .clip_rounded(card_radius)
            .pixels_fit(&cached.to_rune_pixels(), SurfaceFit::Fill),
        ScaledImageStatus::Failed => placeholder(),
    }
}

fn render_hdr_badge(entry: &WallpaperCatalogEntry, look: &KylverLook, badge_radius: f32) -> El {
    el().key(format!("wp-hdr-badge:{}", entry.path))
        .absolute(12.0, 12.0)
        .px(8.0)
        .py(4.0)
        .radius(badge_radius)
        .fill(look.bg_base)
        .border(1.0, look.border_base)
        .center()
        .child(
            text("HDR")
                .font(body_font(
                    look,
                    FontSpec {
                        size: 10.0,
                        weight: 700.0,
                    },
                ))
                .color(look.text_strong),
        )
}

fn render_active_badge(entry: &WallpaperCatalogEntry, ctx: &WallpaperCardCtx<'_>, r: f32) -> El {
    el().key(format!("wp-active-badge:{}", entry.path))
        .absolute(ctx.hero_w - 38.0, 12.0)
        .size(26.0, 26.0)
        .radius(r)
        .fill(ctx.look.accent)
        .center()
        .child(
            text("\u{2713}")
                .font(body_font(
                    ctx.look,
                    FontSpec {
                        size: 13.0,
                        weight: 700.0,
                    },
                ))
                .color(ctx.look.bg_base),
        )
}

pub(super) fn render_wallpaper_card(
    state: &WallpaperPickerState,
    index: usize,
    transform: CardTransform,
    ctx: WallpaperCardCtx<'_>,
) -> El {
    let entry = &state.wallpapers[index];
    let card_radius = resolve_radius(ctx.corner_radius, 14.0);
    let badge_radius = pill_radius(ctx.corner_radius);
    let applied = state.is_applied(entry);
    let desc = entry_description(CardDescription {
        entry,
        index,
        count: state.wallpapers.len(),
        selected: transform.is_active,
        applied,
    });
    let label = if transform.is_active {
        format!("Apply {desc}")
    } else {
        format!("Select {desc}")
    };
    let spring = card_motion(ctx.reduce_motion);
    let media = render_card_media(state, entry, transform, &ctx);
    let mut card = el()
        .key(format!("wp-card:{}", entry.path))
        .label(label)
        .absolute(transform.x, transform.y)
        .size(ctx.hero_w, ctx.hero_h)
        .radius(card_radius)
        .fill(ctx.look.bg_raised)
        .clip_rounded(card_radius)
        .offset(transform.translate_x, transform.translate_y)
        .scale(transform.scale)
        .opacity(transform.opacity)
        .paint_order(transform.z_index as i16)
        .press_scale(0.985)
        .motion(spring)
        .child(media);
    if entry.is_hdr {
        card = card.child(render_hdr_badge(entry, ctx.look, badge_radius));
    }
    if applied {
        card = card.child(render_active_badge(entry, &ctx, badge_radius));
    }
    let card = card.on_press(ctx.on_click).child(
        el().key(format!("wp-card-scrim:{}", entry.path))
            .absolute(0.0, 0.0)
            .size(ctx.hero_w, ctx.hero_h)
            .radius(card_radius)
            .fill(Color::srgba_u8(0, 0, 0, 0xff))
            .opacity(card_scrim_opacity(CardScrim {
                abs_delta: transform.abs_delta,
                is_light: ctx.is_light,
            }))
            .motion(spring),
    );
    match card_inactive_shadow(transform.is_active) {
        Some(shadow) => card.box_shadow(shadow),
        None => card,
    }
}
