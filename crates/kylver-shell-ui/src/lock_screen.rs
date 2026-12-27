// SPDX-License-Identifier: MIT

mod card;
mod palette;
#[cfg(test)]
mod tests;

use std::f32::consts::PI;
use std::sync::Arc;

use kylver_kit::fonts::register_shell_fonts_on_runtime;
use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{
    PanelStyle, resolve_panel_radius, resolve_pill_radius, scale_text_style,
};
use kylver_shell_core::{
    LockFontSetupFn, LockMediaCommand, LockPowerAction, LockSurfaceState, LockUiAction,
};
use kylver_tokens::SemanticTokens;
use rune::{Color, Cursor, Cx, El, Family, SurfaceFit, TextStyle, col, el, row, spacer, text};

pub use card::{AUTH_CARD_WIDTH, AVATAR_SIZE_PX, PASSWORD_FIELD_HEIGHT};
pub use palette::{
    LockScreenPalette, MIN_LOCK_CONTRAST_RATIO, composite_srgb_over, linear_contrast_ratio,
};
pub(crate) use palette::{MIN_LOCK_TEXT_CONTRAST_RATIO, ensure_hue_contrast};

use card::{AuthCardStyle, build_auth_card, xkb_layout_label};
use palette::InkQuery;

#[must_use]
pub fn readable_accent_ink(
    look: &KylverLook,
    backdrop: Color,
    rest_fill: Color,
    hover_fill: Color,
    press_fill: Color,
) -> Color {
    readable_ink_for_preferred(
        look,
        look.text_accent,
        backdrop,
        rest_fill,
        hover_fill,
        press_fill,
    )
}

#[must_use]
pub fn readable_ink_for_preferred(
    look: &KylverLook,
    preferred: Color,
    backdrop: Color,
    rest_fill: Color,
    hover_fill: Color,
    press_fill: Color,
) -> Color {
    InkQuery {
        preferred,
        backdrop,
        fills: [rest_fill, hover_fill, press_fill],
        min_ratio: MIN_LOCK_CONTRAST_RATIO,
    }
    .resolve(look)
}

const NARROW_VIEWPORT_WIDTH: f32 = 480.0;

const SHORT_VIEWPORT_HEIGHT: f32 = 560.0;

const MAX_MEDIA_LABEL_CHARS: usize = 40;

#[must_use]
pub fn lock_screen_font_setup() -> LockFontSetupFn {
    Arc::new(|runtime, tokens: &SemanticTokens| {
        let look = KylverLook::from_tokens(tokens);
        let _ = register_shell_fonts_on_runtime(runtime, Some(&look.families));
    })
}

#[must_use]
pub fn lock_screen_view(state: &LockSurfaceState, _cx: &mut Cx<LockSurfaceState>) -> El {
    LockScreenView::render(state)
}

pub struct LockScreenView;

struct MediaControlSpec {
    key: &'static str,
    icon: IconName,
    enabled: bool,
    command: LockMediaCommand,
}

impl LockScreenView {
    #[must_use]
    pub fn render(state: &LockSurfaceState) -> El {
        let mut look = KylverLook::from_tokens(&state.tokens);
        if state.tokens.effects.shell_inherit_decorations
            && let Some(dec) = state.decoration.as_ref()
        {
            let chrome = crate::resolve_shell_decoration_chrome(
                &dec.pack_id,
                &dec.spec,
                &state.tokens,
                &look,
            );
            look = look.with_decoration(chrome);
        }
        Self::render_with_look(state, &look)
    }

    #[must_use]
    pub fn render_with_look(state: &LockSurfaceState, look: &KylverLook) -> El {
        let pal = LockScreenPalette::from_look(look);
        let pstyle = PanelStyle::from_look(look);
        let is_narrow = (state.width as f32) < NARROW_VIEWPORT_WIDTH;
        let is_short = (state.height as f32) < SHORT_VIEWPORT_HEIGHT;
        let outer_px = if is_narrow { 16.0 } else { 28.0 };
        let outer_py = if is_short { 16.0 } else { 24.0 };

        let top_slot = match Self::build_top_status_strip(state, &pal, pstyle) {
            Some(strip) => row().w_full().justify_end().items_center().child(strip),
            None => el().h(32.0),
        };
        let mut center_col = col()
            .key("lock-center-column")
            .items_center()
            .gap(if is_short { 16.0 } else { 24.0 })
            .child(Self::build_hero_clock(state, &pal, pstyle, is_narrow));

        if state.is_primary {
            let card_width = AUTH_CARD_WIDTH.min((state.width as f32 - outer_px * 2.0).max(240.0));
            let style = AuthCardStyle::new(look, &pal, pstyle, card_width);
            center_col = center_col.child(build_auth_card(state, &style));
        }

        let bottom_slot = if state.is_primary && state.show_power_pills {
            row()
                .w_full()
                .justify_center()
                .items_center()
                .child(Self::build_power_pills(state, &pal, pstyle, is_narrow))
        } else {
            el().h(32.0)
        };

        let foreground = col()
            .key("lock-foreground")
            .w_full()
            .h_full()
            .px(outer_px)
            .py(outer_py)
            .child(top_slot)
            .child(spacer())
            .child(
                row()
                    .w_full()
                    .justify_center()
                    .items_center()
                    .child(center_col),
            )
            .child(spacer())
            .child(bottom_slot);

        el().key("lock-root")
            .w_full()
            .h_full()
            .child(Self::build_backdrop(state, &pal))
            .child(foreground)
    }

    fn build_backdrop(state: &LockSurfaceState, pal: &LockScreenPalette) -> El {
        // Keep an opaque theme gradient beneath any optional wallpaper image so contrast holds
        // when `ImageAtlas` pixel uploads are absent.
        let mut layer = el()
            .key("lock-backdrop")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .linear_gradient(PI, [(0.0, pal.gradient_top), (1.0, pal.gradient_bottom)])
            .on_press(|s: &mut LockSurfaceState| {
                if s.pending_power_confirm.is_some() {
                    s.push_action(LockUiAction::DismissPowerConfirm);
                }
            });

        if let Some(px) = state.wallpaper_pixels.as_ref() {
            layer = layer
                .child(
                    el().key("lock-wallpaper-image")
                        .absolute(0.0, 0.0)
                        .w_full()
                        .h_full()
                        .pixels_fit(px, SurfaceFit::Fill),
                )
                .child(
                    el().key("lock-wallpaper-scrim")
                        .absolute(0.0, 0.0)
                        .w_full()
                        .h_full()
                        .fill(pal.wallpaper_scrim),
                );
        }

        layer
    }

    fn build_top_status_strip(
        state: &LockSurfaceState,
        pal: &LockScreenPalette,
        pstyle: PanelStyle,
    ) -> Option<El> {
        let label_style = scale_text_style(
            TextStyle::new(12.0, 500.0).family(Family::Mono).lh(16.0),
            pstyle.font_scale,
        );
        let mut items = Vec::new();
        if let Some(media_el) = Self::media_pill(state, pal, label_style, pstyle) {
            items.push(media_el);
        }
        if !state.is_primary {
            items.push(Self::xkb_strip_pill(state, pal, label_style));
        }
        if state.battery.is_present {
            items.push(Self::battery_pill(state, pal, label_style));
        }
        if items.is_empty() {
            return None;
        }

        let pill_radius = resolve_pill_radius(999.0, pstyle.corner_radius);
        let mut strip = row()
            .key("lock-top-status-strip")
            .items_center()
            .gap(12.0)
            .px(14.0)
            .py(7.0)
            .radius(pill_radius)
            .fill(pal.pill_bg)
            .border(1.0, pal.pill_border);
        for (idx, item) in items.into_iter().enumerate() {
            if idx > 0 {
                strip = strip.child(el().w(1.0).h(12.0).fill(pal.pill_border));
            }
            strip = strip.child(item);
        }
        Some(strip)
    }

    fn xkb_strip_pill(
        state: &LockSurfaceState,
        pal: &LockScreenPalette,
        label_style: TextStyle,
    ) -> El {
        row()
            .key("lock-xkb-badge")
            .items_center()
            .gap(6.0)
            .child(icon_el(IconName::Keyboard, 14.0, pal.pill_muted_ink))
            .child(
                text(xkb_layout_label(&state.xkb_layout))
                    .font(label_style)
                    .color(pal.pill_ink),
            )
    }

    fn media_pill(
        state: &LockSurfaceState,
        pal: &LockScreenPalette,
        label_style: TextStyle,
        pstyle: PanelStyle,
    ) -> Option<El> {
        let media = state.media.as_ref()?;
        let raw_label = media.compact_label();
        if raw_label.is_empty() {
            return None;
        }
        let toggle_icon = if media.playing {
            IconName::Pause
        } else {
            IconName::Play
        };
        let buttons = [
            MediaControlSpec {
                key: "lock-media-prev",
                icon: IconName::SkipBack,
                enabled: media.can_previous(),
                command: LockMediaCommand::Previous,
            },
            MediaControlSpec {
                key: "lock-media-play-pause",
                icon: toggle_icon,
                enabled: media.can_toggle_playback(),
                command: LockMediaCommand::PlayPause,
            },
            MediaControlSpec {
                key: "lock-media-next",
                icon: IconName::SkipForward,
                enabled: media.can_next(),
                command: LockMediaCommand::Next,
            },
        ];
        let mut controls = row().key("lock-media-controls").items_center().gap(2.0);
        for spec in buttons {
            controls = controls.child(Self::media_control_button(spec, pal, pstyle));
        }
        Some(
            row()
                .key("lock-media-pill")
                .items_center()
                .gap(8.0)
                .child(controls)
                .child(
                    text(truncate_label(&raw_label, MAX_MEDIA_LABEL_CHARS))
                        .font(label_style)
                        .color(pal.pill_ink),
                ),
        )
    }

    fn media_control_button(
        spec: MediaControlSpec,
        pal: &LockScreenPalette,
        pstyle: PanelStyle,
    ) -> El {
        let radius = resolve_pill_radius(999.0, pstyle.corner_radius);
        let icon_color = if spec.enabled {
            pal.pill_ink
        } else {
            pal.pill_muted_ink
        };
        let btn = el()
            .key(spec.key)
            .size(22.0, 22.0)
            .radius(radius)
            .center()
            .child(icon_el(spec.icon, 13.0, icon_color));
        if spec.enabled {
            let command = spec.command;
            btn.hover_fill(pal.pill_hover)
                .press_fill(pal.pill_press)
                .press_scale(0.94)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut LockSurfaceState| {
                    s.push_action(LockUiAction::MediaCommand(command));
                })
        } else {
            btn.disabled(true).opacity(0.4).cursor(Cursor::Default)
        }
    }

    fn battery_pill(
        state: &LockSurfaceState,
        pal: &LockScreenPalette,
        label_style: TextStyle,
    ) -> El {
        let pct = state.battery.percentage.clamp(0.0, 100.0).round() as u32;
        let bat_icon = if state.battery.state.is_charging_or_full() {
            IconName::BatteryCharging
        } else if pct < 20 {
            IconName::BatteryLow
        } else {
            IconName::Battery
        };
        row()
            .key("lock-battery-pill")
            .items_center()
            .gap(6.0)
            .child(icon_el(bat_icon, 14.0, pal.pill_ink))
            .child(
                text(format!("{pct}%"))
                    .font(label_style)
                    .color(pal.pill_ink),
            )
    }

    fn build_hero_clock(
        state: &LockSurfaceState,
        pal: &LockScreenPalette,
        pstyle: PanelStyle,
        is_narrow: bool,
    ) -> El {
        let (clock_size, clock_lh) = if is_narrow {
            (56.0, 62.0)
        } else {
            (72.0, 78.0)
        };
        let clock_style = scale_text_style(
            TextStyle::new(clock_size, 600.0)
                .family(Family::Mono)
                .lh(clock_lh),
            pstyle.font_scale,
        );
        let date_style = scale_text_style(
            TextStyle::new(16.0, 400.0).family(Family::Sans).lh(22.0),
            pstyle.font_scale,
        );
        col()
            .key("lock-hero-clock")
            .items_center()
            .gap(6.0)
            .child(
                text(&state.time_text)
                    .font(clock_style)
                    .color(pal.hero_clock_ink),
            )
            .child(
                text(&state.date_text)
                    .font(date_style)
                    .color(pal.hero_date_ink),
            )
    }

    fn build_power_pills(
        state: &LockSurfaceState,
        pal: &LockScreenPalette,
        pstyle: PanelStyle,
        is_narrow: bool,
    ) -> El {
        let actions = [
            (
                LockPowerAction::Suspend,
                IconName::Moon,
                "lock-power-suspend",
            ),
            (
                LockPowerAction::Reboot,
                IconName::RotateCw,
                "lock-power-reboot",
            ),
            (
                LockPowerAction::Shutdown,
                IconName::Power,
                "lock-power-shutdown",
            ),
        ];
        let mut container = row()
            .key("lock-power-pills")
            .flex_wrap()
            .justify_center()
            .items_center()
            .gap(if is_narrow { 8.0 } else { 18.0 });
        for (action, icon_name, key_name) in actions {
            container = container.child(Self::power_item(
                (action, icon_name, key_name),
                state.pending_power_confirm == Some(action),
                pal,
                (pstyle, is_narrow),
            ));
        }
        container
    }

    fn power_item(
        (action, icon_name, key_name): (LockPowerAction, IconName, &'static str),
        armed: bool,
        pal: &LockScreenPalette,
        (pstyle, is_narrow): (PanelStyle, bool),
    ) -> El {
        let item_radius = resolve_panel_radius(
            if pstyle.corner_radius <= 0.0 {
                0.0
            } else {
                8.0
            },
            pstyle.corner_radius,
        );
        let text_style = scale_text_style(
            TextStyle::new(13.0, 500.0).family(Family::Sans).lh(18.0),
            pstyle.font_scale,
        );
        let label = if armed {
            action.confirm_label()
        } else {
            action.label()
        };
        let base = row()
            .key(key_name)
            .items_center()
            .gap(7.0)
            .px(if is_narrow { 8.0 } else { 10.0 })
            .py(6.0)
            .radius(item_radius)
            .press_scale(0.97)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut LockSurfaceState| {
                s.push_action(LockUiAction::PowerTap(action));
            });

        let (styled, text_ink, icon_ink) = if armed {
            let s = base
                .fill(pal.confirm_bg)
                .hover_fill(pal.confirm_hover)
                .press_fill(pal.confirm_press)
                .border(1.0, pal.confirm_border);
            (s, pal.confirm_ink, pal.confirm_ink)
        } else {
            let s = base
                .hover_fill(pal.footer_hover)
                .press_fill(pal.footer_press);
            (s, pal.footer_ink, pal.footer_icon_ink)
        };
        styled
            .child(icon_el(icon_name, 15.0, icon_ink))
            .child(text(label).font(text_style).color(text_ink))
    }
}

fn truncate_label(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = trimmed.chars().take(keep).collect();
    out.push('…');
    out
}
