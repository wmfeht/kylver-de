// SPDX-License-Identifier: MIT

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{
    PanelStyle, panel_card_frame_with_effects, resolve_panel_radius, resolve_pill_radius,
    scale_text_style,
};
use kylver_shell_core::{LockSurfaceState, LockUiAction, MAX_DISPLAYED_PASSWORD_DOTS};
use rune::{Cursor, El, Family, SurfaceFit, TextStyle, col, el, row, text};

use super::LockScreenPalette;

pub const AUTH_CARD_WIDTH: f32 = 420.0;

pub const PASSWORD_FIELD_HEIGHT: f32 = 44.0;

pub const AVATAR_SIZE_PX: f32 = 56.0;

pub(crate) const PASSWORD_DOT_SIZE_PX: f32 = 5.5;

pub(crate) const PASSWORD_DOT_GAP_PX: f32 = 3.0;

pub(crate) const PASSWORD_CARET_WIDTH_PX: f32 = 2.0;

pub(crate) const DEFAULT_ERROR_HINT: &str = "Check your keyboard layout and try again.";

const LONG_SINGLE_ERROR_THRESHOLD: usize = 48;

pub(crate) struct AuthCardStyle<'a> {
    pub(crate) look: &'a KylverLook,
    pub(crate) pal: &'a LockScreenPalette,
    pub(crate) pstyle: PanelStyle,
    pub(crate) card_width: f32,
    pub(crate) inner_radius: f32,
}

impl<'a> AuthCardStyle<'a> {
    pub(crate) fn new(
        look: &'a KylverLook,
        pal: &'a LockScreenPalette,
        pstyle: PanelStyle,
        card_width: f32,
    ) -> Self {
        let inner_radius = resolve_panel_radius(
            look.concentric_round(14.0, 10.0).max(look.round(8.0)),
            pstyle.corner_radius,
        );
        Self {
            look,
            pal,
            pstyle,
            card_width,
            inner_radius,
        }
    }
}

pub(crate) fn xkb_layout_label(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() { "US" } else { trimmed }
}

pub(crate) fn split_error_message(raw: &str) -> (&str, Option<&str>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ("Authentication failed.", Some(DEFAULT_ERROR_HINT));
    }
    let split = trimmed
        .split_once(". ")
        .or_else(|| trimmed.split_once(".\n"));
    if let Some((head, tail)) = split
        && !tail.trim().is_empty()
    {
        return (&trimmed[..head.len() + 1], Some(tail.trim()));
    }
    let hint =
        (trimmed.chars().count() <= LONG_SINGLE_ERROR_THRESHOLD).then_some(DEFAULT_ERROR_HINT);
    (trimmed, hint)
}

pub(crate) fn build_auth_card(state: &LockSurfaceState, style: &AuthCardStyle<'_>) -> El {
    let card_radius = resolve_panel_radius(style.look.round(14.0), style.pstyle.corner_radius);
    let mut children = vec![
        build_user_identity_row(state, style),
        el().key("lock-header-divider")
            .w_full()
            .h(1.0)
            .fill(style.pal.divider),
        build_cue_row(state, style),
        build_password_field(state, style),
    ];
    if let Some(err_msg) = state.error_message.as_deref() {
        children.push(error_banner(state, err_msg, style));
    }

    // `panel_card_frame_with_effects` applies 14 px outer padding; extra padding yields
    // 20 px visual inset on desktop and 16 px on narrow viewports.
    let body_pad = if style.card_width < 380.0 { 2.0 } else { 6.0 };
    let card_body = col()
        .w_full()
        .padding(body_pad)
        .gap(14.0)
        .children(children);

    let card = panel_card_frame_with_effects(
        "lock-auth-card",
        "Session lock authentication",
        style.card_width,
        card_radius,
        1.0,
        style.look,
        Some(&style.look.effects),
        [card_body],
    );

    let shake_x = if state.shake_offset_x.is_finite() {
        state.shake_offset_x
    } else {
        0.0
    };
    if shake_x.abs() > 0.01 {
        card.offset(shake_x, 0.0)
    } else {
        card
    }
}

fn build_user_identity_row(state: &LockSurfaceState, style: &AuthCardStyle<'_>) -> El {
    let (pal, pstyle) = (style.pal, style.pstyle);
    let name_style = scale_text_style(
        TextStyle::new(16.0, 600.0).family(Family::Sans).lh(21.0),
        pstyle.font_scale,
    );
    let host_style = scale_text_style(
        TextStyle::new(12.0, 400.0).family(Family::Mono).lh(16.0),
        pstyle.font_scale,
    );
    let display = if state.display_name.trim().is_empty() {
        state.username.as_str()
    } else {
        state.display_name.as_str()
    };

    row()
        .key("lock-user-identity")
        .w_full()
        .items_center()
        .gap(14.0)
        .child(build_avatar(state, style))
        .child(
            col()
                .gap(2.0)
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text(display)
                        .font(name_style)
                        .color(pal.card_title_ink)
                        .wrap(),
                )
                .child(
                    text(format!("{}@{}", state.username, state.hostname))
                        .font(host_style)
                        .color(pal.card_muted_ink)
                        .wrap(),
                ),
        )
        .child(icon_el(IconName::Lock, 18.0, pal.lock_icon_ink))
}

fn build_avatar(state: &LockSurfaceState, style: &AuthCardStyle<'_>) -> El {
    let avatar_radius = resolve_panel_radius(style.look.round(10.0), style.pstyle.corner_radius);
    let initials_style = scale_text_style(
        TextStyle::new(20.0, 600.0).family(Family::Mono).lh(24.0),
        style.pstyle.font_scale,
    );
    // Keep the initials base beneath any optional avatar image so missing atlas uploads
    // never leave an empty badge.
    let mut avatar_el = el()
        .key("lock-user-avatar-initials")
        .size(AVATAR_SIZE_PX, AVATAR_SIZE_PX)
        .radius(avatar_radius)
        .fill(style.pal.avatar_bg)
        .center()
        .child(
            text(state.user_initials())
                .font(initials_style)
                .color(style.pal.avatar_ink),
        );
    if let Some(px) = state.avatar_pixels.as_ref() {
        avatar_el = avatar_el.child(
            el().key("lock-user-avatar-image")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .clip_rounded(avatar_radius)
                .pixels_fit(px, SurfaceFit::Fill),
        );
    }
    avatar_el
}

fn build_cue_row(state: &LockSurfaceState, style: &AuthCardStyle<'_>) -> El {
    let (look, pal, pstyle) = (style.look, style.pal, style.pstyle);
    let badge_radius = resolve_panel_radius(look.round(6.0), pstyle.corner_radius);
    let xkb_style = scale_text_style(
        TextStyle::new(12.0, 600.0).family(Family::Mono).lh(16.0),
        pstyle.font_scale,
    );
    let xkb_badge = row()
        .key("lock-xkb-badge")
        .items_center()
        .gap(6.0)
        .px(10.0)
        .py(5.0)
        .min_w(0.0)
        .radius(badge_radius)
        .fill(pal.xkb_bg)
        .border(1.0, pal.xkb_border)
        .child(icon_el(IconName::Keyboard, 14.0, pal.xkb_icon_ink))
        .child(
            text(xkb_layout_label(&state.xkb_layout))
                .font(xkb_style)
                .color(pal.xkb_ink)
                .wrap(),
        );

    let mut cue_row = row()
        .key("lock-cue-row")
        .w_full()
        .flex_wrap()
        .justify_between()
        .items_center()
        .gap(8.0)
        .child(xkb_badge);
    if state.caps_lock {
        cue_row = cue_row.child(caps_warning(pal, pstyle));
    }
    cue_row
}

fn caps_warning(pal: &LockScreenPalette, pstyle: PanelStyle) -> El {
    let caps_style = scale_text_style(
        TextStyle::new(12.0, 600.0).family(Family::Sans).lh(16.0),
        pstyle.font_scale,
    );
    row()
        .key("lock-caps-lock-badge")
        .items_center()
        .gap(6.0)
        .py(2.0)
        .min_w(0.0)
        .child(icon_el(IconName::Warning, 15.0, pal.warning_ink))
        .child(
            text("Caps Lock is on")
                .font(caps_style)
                .color(pal.warning_ink)
                .wrap(),
        )
}

fn error_banner(state: &LockSurfaceState, err_msg: &str, style: &AuthCardStyle<'_>) -> El {
    let (pal, pstyle, inner_radius) = (style.pal, style.pstyle, style.inner_radius);
    let title_style = scale_text_style(
        TextStyle::new(13.0, 700.0).family(Family::Sans).lh(18.0),
        pstyle.font_scale,
    );
    let body_style = scale_text_style(
        TextStyle::new(12.5, 400.0).family(Family::Sans).lh(17.0),
        pstyle.font_scale,
    );
    let (title, detail) = split_error_message(err_msg);

    let mut title_row = row().w_full().items_center().gap(6.0).child(
        text(title)
            .font(title_style)
            .color(pal.error_ink)
            .grow(1.0)
            .min_w(0.0)
            .wrap(),
    );
    if state.failed_attempts > 1 {
        title_row = title_row.child(
            text(format!("×{}", state.failed_attempts))
                .font(title_style)
                .color(pal.error_ink),
        );
    }

    let mut text_col = col().grow(1.0).min_w(0.0).gap(2.0).child(title_row);
    if let Some(body) = detail {
        text_col = text_col.child(text(body).font(body_style).color(pal.error_body_ink).wrap());
    }

    row()
        .key("lock-error-banner")
        .w_full()
        .items_center()
        .gap(10.0)
        .px(12.0)
        .py(10.0)
        .radius(inner_radius)
        .fill(pal.error_bg)
        .border(1.0, pal.error_border)
        .child(icon_el(IconName::ShieldAlert, 18.0, pal.error_ink))
        .child(text_col)
}

fn build_password_field(state: &LockSurfaceState, style: &AuthCardStyle<'_>) -> El {
    let pal = style.pal;
    let dot_count = state.displayed_dot_count().min(MAX_DISPLAYED_PASSWORD_DOTS);
    row()
        .key("lock-password-field")
        .w_full()
        .h(PASSWORD_FIELD_HEIGHT)
        .pl(12.0)
        .pr(6.0)
        .items_center()
        .gap(8.0)
        .radius(style.inner_radius)
        .fill(pal.field_bg)
        .border(2.0, pal.field_border)
        .child(icon_el(IconName::Key, 16.0, pal.field_icon_ink))
        .child(password_content(state, style, dot_count))
        .child(submit_button(state, style))
}

fn password_caret(look: &KylverLook) -> El {
    el().key("lock-password-caret")
        .w(PASSWORD_CARET_WIDTH_PX)
        .h(18.0)
        .radius(if look.roundness <= 0.0 { 0.0 } else { 1.0 })
        .fill(look.text_strong)
}

fn password_content(state: &LockSurfaceState, style: &AuthCardStyle<'_>, dot_count: usize) -> El {
    let (look, pal, pstyle) = (style.look, style.pal, style.pstyle);
    let text_style = scale_text_style(
        TextStyle::new(14.0, 400.0).family(Family::Sans).lh(18.0),
        pstyle.font_scale,
    );
    let content_gap = if !state.verifying && dot_count > 0 {
        PASSWORD_DOT_GAP_PX
    } else {
        6.0
    };
    let mut content = row()
        .key("lock-password-content")
        .items_center()
        .gap(content_gap)
        .grow(1.0)
        .min_w(0.0)
        .clip_rounded(0.0);

    if state.verifying {
        return content
            .child(icon_el(IconName::Clock, 15.0, pal.field_placeholder_ink))
            .child(
                text("Verifying...")
                    .font(text_style)
                    .color(pal.field_placeholder_ink),
            );
    }
    if dot_count == 0 {
        return content.child(password_caret(look)).child(
            text("Enter password")
                .font(text_style)
                .color(pal.field_placeholder_ink),
        );
    }

    let dot_radius = resolve_pill_radius(PASSWORD_DOT_SIZE_PX * 0.5, pstyle.corner_radius);
    for _ in 0..dot_count {
        content = content.child(
            el().size(PASSWORD_DOT_SIZE_PX, PASSWORD_DOT_SIZE_PX)
                .radius(dot_radius)
                .fill(pal.field_ink),
        );
    }
    content.child(password_caret(look))
}

fn submit_button(state: &LockSurfaceState, style: &AuthCardStyle<'_>) -> El {
    let (look, pal, pstyle) = (style.look, style.pal, style.pstyle);
    let btn_radius = resolve_panel_radius(look.round(6.0), pstyle.corner_radius);
    let icon_name = if state.verifying {
        IconName::Clock
    } else {
        IconName::ArrowRight
    };
    let btn = el()
        .key("lock-submit-button")
        .size(32.0, 32.0)
        .radius(btn_radius)
        .fill(pal.submit_bg)
        .center()
        .child(icon_el(icon_name, 16.0, pal.submit_ink));

    if state.verifying {
        btn
    } else {
        btn.hover_fill(pal.submit_hover)
            .press_fill(pal.submit_press)
            .press_scale(0.96)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut LockSurfaceState| {
                s.push_action(LockUiAction::SubmitPassword);
            })
    }
}
