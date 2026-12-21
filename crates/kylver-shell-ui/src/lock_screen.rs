// SPDX-License-Identifier: MIT

//! GPU-free Rune lock screen UI built strictly with [`rune::El`], [`kylver_kit::KylverLook`],
//! and [`kylver_kit::panel_ui`].
//!
//! Renders:
//! - Blurred/dimmed active wallpaper backdrop (with theme-polarity scrim) or subtle vertical theme
//!   gradient when wallpaper is unset or video.
//! - Top status strip (active XKB layout badge, battery pill hidden when `!battery.is_present`,
//!   and optional compact MPRIS media indicator).
//! - Hero Clock (`72 px` tabular) & Date (`16 px`).
//! - Primary output interactive auth card (`420 px`, `panel_card_frame_with_effects`): circular
//!   avatar/initials + display name & `username@hostname`, masked password input field (`44 px`,
//!   max 32 dots + caret + inline submit button + verifying indicator), Caps Lock warning pill,
//!   and error/faillock banner with damped horizontal shake offset.
//! - Bottom Quick Power Action Pills (Suspend, Reboot, Shutdown — Reboot & Shutdown require a
//!   second confirmation tap within 4 seconds via inline `"Click again to reboot/shut down"`).
//! - Secondary outputs showing backdrop + top strip + centered Hero Clock & Date.

use std::f32::consts::PI;
use std::sync::Arc;

use kylver_kit::fonts::register_shell_fonts_on_runtime;
use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{
    PanelStyle, panel_card_frame_with_effects, resolve_panel_radius, resolve_pill_radius,
    scale_text_style,
};
use kylver_shell_core::{
    LockFontSetupFn, LockMediaCommand, LockPowerAction, LockSurfaceState, LockUiAction,
    MAX_DISPLAYED_PASSWORD_DOTS,
};
use kylver_tokens::SemanticTokens;
use rune::{Color, Cursor, Cx, El, Family, SurfaceFit, TextStyle, col, el, row, spacer, text};

/// Canonical width of the primary output authentication card in logical pixels.
pub const AUTH_CARD_WIDTH: f32 = 420.0;

/// Canonical height of the masked password input field in logical pixels.
pub const PASSWORD_FIELD_HEIGHT: f32 = 44.0;

/// Canonical diameter of the circular user avatar or initials badge in logical pixels.
pub const AVATAR_SIZE_PX: f32 = 56.0;

/// Minimum WCAG non-text / interactive component contrast ratio enforced on dark and light themes.
pub const MIN_LOCK_CONTRAST_RATIO: f32 = 3.0;

/// Diameter of each masked password dot in logical pixels (sized so 32 dots + caret fit inside
/// the password field without colliding with the submit button).
const PASSWORD_DOT_SIZE_PX: f32 = 6.0;

/// Horizontal spacing between masked password dots in logical pixels.
const PASSWORD_DOT_GAP_PX: f32 = 3.5;

/// Width of the password input caret bar in logical pixels.
const PASSWORD_CARET_WIDTH_PX: f32 = 2.0;

/// Maximum displayed characters for the compact media track pill before ellipsizing.
const MAX_MEDIA_LABEL_CHARS: usize = 40;

fn unit_channel(c: f32) -> f32 {
    if c.is_finite() {
        c.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Converts a linear light channel in `[0.0, 1.0]` to sRGB.
fn linear_to_srgb(c: f32) -> f32 {
    let clamped = unit_channel(c);
    if clamped <= 0.003_130_8 {
        clamped * 12.92
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    }
}

/// Converts an sRGB channel in `[0.0, 1.0]` to linear light.
fn srgb_to_linear(c: f32) -> f32 {
    let clamped = unit_channel(c);
    if clamped <= 0.04045 {
        clamped / 12.92
    } else {
        ((clamped + 0.055) / 1.055).powf(2.4)
    }
}

/// Composites `fg` over opaque linear `bg` using sRGB alpha blending (matching Rune's render
/// target compositing) and returns the resulting opaque linear [`Color`].
#[must_use]
pub fn composite_srgb_over(fg: Color, bg: Color) -> Color {
    let a = if fg.a.is_finite() {
        fg.a.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let blend = |f: f32, b: f32| {
        let out_srgb = linear_to_srgb(f) * a + linear_to_srgb(b) * (1.0 - a);
        srgb_to_linear(out_srgb)
    };
    Color {
        r: blend(fg.r, bg.r),
        g: blend(fg.g, bg.g),
        b: blend(fg.b, bg.b),
        a: 1.0,
    }
}

/// Computes the WCAG 2.1 contrast ratio between two opaque linear RGB colors.
#[must_use]
pub fn linear_contrast_ratio(a: Color, b: Color) -> f32 {
    let lum = |c: Color| {
        let [r, g, b_ch] = [c.r, c.g, c.b].map(unit_channel);
        0.2126 * r + 0.7152 * g + 0.0722 * b_ch
    };
    let l1 = lum(a);
    let l2 = lum(b);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// Picks a readable foreground ink for an accent-tinted surface that guarantees at least
/// [`MIN_LOCK_CONTRAST_RATIO`] (`3.0:1`) WCAG contrast across `rest_fill`, `hover_fill`, and
/// `press_fill` composited over `backdrop`.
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

/// Picks a readable foreground ink starting from `preferred` and falling back to theme inks or
/// black/white to guarantee at least [`MIN_LOCK_CONTRAST_RATIO`] (`3.0:1`) across all states.
#[must_use]
pub fn readable_ink_for_preferred(
    look: &KylverLook,
    preferred: Color,
    backdrop: Color,
    rest_fill: Color,
    hover_fill: Color,
    press_fill: Color,
) -> Color {
    let c = &look.kit.c;
    let opaque_backdrop = composite_srgb_over(backdrop, Color::BLACK);
    let surfaces = [
        composite_srgb_over(rest_fill, opaque_backdrop),
        composite_srgb_over(hover_fill, opaque_backdrop),
        composite_srgb_over(press_fill, opaque_backdrop),
    ];
    let min_contrast = |ink: Color| -> f32 {
        let opaque_ink = Color { a: 1.0, ..ink };
        surfaces
            .into_iter()
            .map(|bg| linear_contrast_ratio(opaque_ink, bg))
            .fold(f32::INFINITY, f32::min)
    };

    if min_contrast(preferred) >= MIN_LOCK_CONTRAST_RATIO {
        return Color {
            a: 1.0,
            ..preferred
        };
    }

    let best_of = |candidates: &[Color]| -> (Color, f32) {
        let mut best = candidates[0];
        let mut best_ratio = min_contrast(best);
        for &candidate in &candidates[1..] {
            let ratio = min_contrast(candidate);
            if ratio > best_ratio {
                best = candidate;
                best_ratio = ratio;
            }
        }
        (Color { a: 1.0, ..best }, best_ratio)
    };

    let (theme_ink, theme_ratio) = best_of(&[c.text_strong, c.text_inverse, look.text_base]);
    if theme_ratio >= MIN_LOCK_CONTRAST_RATIO {
        return theme_ink;
    }

    let (extreme_ink, extreme_ratio) = best_of(&[Color::BLACK, Color::WHITE]);
    if extreme_ratio > theme_ratio {
        extreme_ink
    } else {
        theme_ink
    }
}

/// Contrast-verified semantic color palette derived from [`KylverLook`] for [`LockScreenView`].
#[derive(Clone, Copy, Debug)]
pub struct LockScreenPalette {
    /// Gradient top stop when no wallpaper image is active.
    pub gradient_top: Color,
    /// Gradient bottom stop (accent-tinted `bg_base`) when no wallpaper image is active.
    pub gradient_bottom: Color,
    /// Translucent scrim composited over blurred wallpapers to protect clock & pill contrast.
    pub wallpaper_scrim: Color,
    /// Effective opaque backdrop reference color used for contrast computation.
    pub effective_backdrop: Color,
    /// Hero clock primary ink (verified >= 3.0:1 against backdrop).
    pub hero_clock_ink: Color,
    /// Hero date subtitle ink (verified >= 3.0:1 against backdrop).
    pub hero_date_ink: Color,
    /// Translucent pill fill for top status strip and bottom quick power pills.
    pub pill_bg: Color,
    /// Hover fill for interactive pills.
    pub pill_hover: Color,
    /// Press fill for interactive pills.
    pub pill_press: Color,
    /// Border hairline for status and power pills.
    pub pill_border: Color,
    /// Primary foreground ink on pills (verified >= 3.0:1).
    pub pill_ink: Color,
    /// Muted foreground ink on pills (verified >= 3.0:1).
    pub pill_muted_ink: Color,
    /// Card surface backdrop reference color.
    pub card_bg: Color,
    /// Password input field fill (`layer_01`).
    pub field_bg: Color,
    /// Focused password field border.
    pub field_border: Color,
    /// Error password field border.
    pub field_error_border: Color,
    /// Masked password dot & text ink (verified >= 3.0:1 against `field_bg`).
    pub field_ink: Color,
    /// Placeholder ink in password input field (verified >= 3.0:1 against `field_bg`).
    pub field_placeholder_ink: Color,
    /// Avatar initials tile fill (accent-tinted).
    pub avatar_bg: Color,
    /// Avatar initials ink (verified >= 3.0:1 against `avatar_bg`).
    pub avatar_ink: Color,
    /// Inline submit button rest fill.
    pub submit_bg: Color,
    /// Inline submit button hover fill.
    pub submit_hover: Color,
    /// Inline submit button press fill.
    pub submit_press: Color,
    /// Inline submit button border.
    pub submit_border: Color,
    /// Inline submit button arrow ink (verified >= 3.0:1).
    pub submit_ink: Color,
    /// Caps Lock warning pill fill.
    pub warning_bg: Color,
    /// Caps Lock warning pill border.
    pub warning_border: Color,
    /// Caps Lock warning pill ink (verified >= 3.0:1).
    pub warning_ink: Color,
    /// Error / lockout banner fill.
    pub error_bg: Color,
    /// Error / lockout banner border.
    pub error_border: Color,
    /// Error / lockout banner ink (verified >= 3.0:1).
    pub error_ink: Color,
    /// Armed destructive power pill fill (second tap confirmation).
    pub confirm_bg: Color,
    /// Armed destructive power pill hover fill.
    pub confirm_hover: Color,
    /// Armed destructive power pill press fill.
    pub confirm_press: Color,
    /// Armed destructive power pill border.
    pub confirm_border: Color,
    /// Armed destructive power pill ink (verified >= 3.0:1).
    pub confirm_ink: Color,
}

struct ControlFills {
    rest: Color,
    hover: Color,
    press: Color,
    border: Color,
}

impl ControlFills {
    fn pill(look: &KylverLook) -> Self {
        let kit = &look.kit;
        let pill_alpha = if look.is_light { 0.86 } else { 0.78 };
        let pill_bg = kit.alpha(look.bg_overlay, pill_alpha);
        let pill_hover = kit.alpha(look.bg_elevated, (pill_alpha + 0.10).min(0.98));
        let pill_press = kit.alpha(look.bg_raised, (pill_alpha + 0.16).min(1.0));
        let pill_border = kit.alpha(look.border_base, if look.is_light { 0.75 } else { 0.65 });
        Self {
            rest: pill_bg,
            hover: pill_hover,
            press: pill_press,
            border: pill_border,
        }
    }

    fn submit(look: &KylverLook) -> Self {
        let kit = &look.kit;
        let submit_bg = kit.alpha(look.accent, if look.is_light { 0.16 } else { 0.22 });
        let submit_hover = kit.alpha(look.accent, if look.is_light { 0.26 } else { 0.34 });
        let submit_press = kit.alpha(look.accent, if look.is_light { 0.34 } else { 0.44 });
        let submit_border = kit.alpha(look.accent, 0.50);
        Self {
            rest: submit_bg,
            hover: submit_hover,
            press: submit_press,
            border: submit_border,
        }
    }

    fn confirm(look: &KylverLook) -> Self {
        let kit = &look.kit;
        let confirm_bg = kit.alpha(look.text_danger, if look.is_light { 0.18 } else { 0.24 });
        let confirm_hover = kit.alpha(look.text_danger, if look.is_light { 0.28 } else { 0.34 });
        let confirm_press = kit.alpha(look.text_danger, if look.is_light { 0.36 } else { 0.44 });
        let confirm_border = kit.alpha(look.text_danger, 0.72);
        Self {
            rest: confirm_bg,
            hover: confirm_hover,
            press: confirm_press,
            border: confirm_border,
        }
    }

    fn ink(&self, look: &KylverLook, preferred: Color, backdrop: Color) -> Color {
        readable_ink_for_preferred(look, preferred, backdrop, self.rest, self.hover, self.press)
    }
}

fn static_ink(look: &KylverLook, preferred: Color, backdrop: Color, fill: Color) -> Color {
    readable_ink_for_preferred(look, preferred, backdrop, fill, fill, fill)
}

fn wallpaper_scrim(look: &KylverLook) -> Color {
    if look.is_light {
        Color {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.48,
        }
    } else {
        Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.48,
        }
    }
}

fn gradient(look: &KylverLook) -> (Color, Color) {
    let gradient_top = Color {
        a: 1.0,
        ..look.bg_base
    };
    let accent_tint_bottom = look
        .kit
        .alpha(look.accent, if look.is_light { 0.14 } else { 0.16 });
    let gradient_bottom = composite_srgb_over(accent_tint_bottom, gradient_top);
    (gradient_top, gradient_bottom)
}

fn hero_inks(look: &KylverLook, backdrop: Color) -> (Color, Color) {
    let ink = |preferred| static_ink(look, preferred, backdrop, Color::TRANSPARENT);
    (ink(look.text_strong), ink(look.text_muted))
}

fn alert_colors(
    look: &KylverLook,
    card_bg: Color,
    tone: Color,
    border_alpha: f32,
) -> (Color, Color, Color) {
    let bg = look
        .kit
        .alpha(tone, if look.is_light { 0.14 } else { 0.18 });
    let border = look.kit.alpha(tone, border_alpha);
    let ink = static_ink(look, tone, card_bg, bg);
    (bg, border, ink)
}

impl LockScreenPalette {
    /// Derives a contrast-checked [`LockScreenPalette`] from `look`.
    #[must_use]
    pub fn from_look(look: &KylverLook) -> Self {
        let kit = &look.kit;
        let c = &kit.c;

        let (gradient_top, gradient_bottom) = gradient(look);
        let wallpaper_scrim = wallpaper_scrim(look);
        let effective_backdrop = gradient_top;
        let (hero_clock_ink, hero_date_ink) = hero_inks(look, effective_backdrop);

        let pill = ControlFills::pill(look);
        let pill_ink = pill.ink(look, look.text_strong, effective_backdrop);
        let pill_muted_ink = pill.ink(look, look.text_muted, effective_backdrop);
        let card_bg =
            composite_srgb_over(look.transparency.panel_fill(c.bg_base), effective_backdrop);
        let field_bg = kit.alpha(c.layer_01, if look.is_light { 0.96 } else { 0.92 });
        let field_border = look.border_accent;
        let field_error_border = look.border_danger;
        let field_ink = static_ink(look, look.text_strong, card_bg, field_bg);
        let field_placeholder_ink = static_ink(look, look.text_muted, card_bg, field_bg);
        let avatar_bg = kit.alpha(look.accent, if look.is_light { 0.16 } else { 0.20 });
        let avatar_ink = readable_accent_ink(look, card_bg, avatar_bg, avatar_bg, avatar_bg);

        let submit = ControlFills::submit(look);
        let submit_ink = submit.ink(look, look.text_accent, field_bg);

        let (warning_bg, warning_border, warning_ink) =
            alert_colors(look, card_bg, look.text_warning, 0.50);
        let (error_bg, error_border, error_ink) =
            alert_colors(look, card_bg, look.text_danger, 0.55);
        let confirm = ControlFills::confirm(look);
        let confirm_ink = confirm.ink(look, look.text_danger, effective_backdrop);
        Self {
            gradient_top,
            gradient_bottom,
            wallpaper_scrim,
            effective_backdrop,
            hero_clock_ink,
            hero_date_ink,
            pill_bg: pill.rest,
            pill_hover: pill.hover,
            pill_press: pill.press,
            pill_border: pill.border,
            pill_ink,
            pill_muted_ink,
            card_bg,
            field_bg,
            field_border,
            field_error_border,
            field_ink,
            field_placeholder_ink,
            avatar_bg,
            avatar_ink,
            submit_bg: submit.rest,
            submit_hover: submit.hover,
            submit_press: submit.press,
            submit_border: submit.border,
            submit_ink,
            warning_bg,
            warning_border,
            warning_ink,
            error_bg,
            error_border,
            error_ink,
            confirm_bg: confirm.rest,
            confirm_hover: confirm.hover,
            confirm_press: confirm.press,
            confirm_border: confirm.border,
            confirm_ink,
        }
    }
}

/// Returns a [`LockFontSetupFn`] that registers Kylver's discovered UI, mono, and Nerd fonts on
/// each per-output lock screen [`rune::Runtime`].
#[must_use]
pub fn lock_screen_font_setup() -> LockFontSetupFn {
    Arc::new(|runtime, tokens: &SemanticTokens| {
        let look = KylverLook::from_tokens(tokens);
        let _ = register_shell_fonts_on_runtime(runtime, Some(&look.families));
    })
}

/// Top-level Rune view function passed to [`kylver_shell_core::NativeSessionLocker::with_view`].
#[must_use]
pub fn lock_screen_view(state: &LockSurfaceState, _cx: &mut Cx<LockSurfaceState>) -> El {
    LockScreenView::render(state)
}

/// Stateless Rune builder for Kylver's native GPU-free lock screen UI.
pub struct LockScreenView;

struct AuthCardStyle<'a> {
    look: &'a KylverLook,
    pal: &'a LockScreenPalette,
    pstyle: PanelStyle,
    inner_radius: f32,
}

struct MediaControlSpec {
    key: &'static str,
    icon: IconName,
    enabled: bool,
    command: LockMediaCommand,
}

impl LockScreenView {
    /// Builds the complete lock screen [`El`] tree for `state` using [`KylverLook`] derived from
    /// `state.tokens` (and optional inherited `state.decoration` when
    /// `state.tokens.effects.shell_inherit_decorations` is enabled).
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

    /// Builds the complete lock screen [`El`] tree for `state` using an explicit [`KylverLook`].
    #[must_use]
    pub fn render_with_look(state: &LockSurfaceState, look: &KylverLook) -> El {
        let pal = LockScreenPalette::from_look(look);
        let pstyle = PanelStyle::from_look(look);

        let backdrop = Self::build_backdrop(state, &pal);
        let top_strip = Self::build_top_status_strip(state, &pal, pstyle);
        let hero_clock = Self::build_hero_clock(state, &pal, pstyle);

        let mut center_col = col()
            .key("lock-center-column")
            .items_center()
            .gap(24.0)
            .child(hero_clock);

        if state.is_primary {
            center_col = center_col.child(Self::build_auth_card(state, look, &pal, pstyle));
        }

        let mut foreground = col()
            .key("lock-foreground")
            .w_full()
            .h_full()
            .px(28.0)
            .py(24.0)
            .child(row().w_full().justify_end().items_center().child(top_strip))
            .child(spacer())
            .child(
                row()
                    .w_full()
                    .justify_center()
                    .items_center()
                    .child(center_col),
            )
            .child(spacer());

        if state.is_primary && state.show_power_pills {
            foreground = foreground.child(
                row()
                    .w_full()
                    .justify_center()
                    .items_center()
                    .child(Self::build_power_pills(state, &pal, pstyle)),
            );
        } else {
            // Keep hero clock optically centered when bottom pills are absent.
            foreground = foreground.child(el().h(36.0));
        }

        el().key("lock-root")
            .w_full()
            .h_full()
            .child(backdrop)
            .child(foreground)
    }

    fn build_backdrop(state: &LockSurfaceState, pal: &LockScreenPalette) -> El {
        // Always paint an opaque theme gradient base beneath any optional `pixels_fit` wallpaper
        // layer so `kylver_rune_surface_v1` (where `ImageAtlas` pixel uploads are not yet
        // transported) keeps full dark & light WCAG contrast instead of showing black under scrim.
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
    ) -> El {
        let pill_radius = resolve_pill_radius(999.0, pstyle.corner_radius);
        let label_style = scale_text_style(
            TextStyle::new(12.0, 500.0).family(Family::Mono).lh(16.0),
            pstyle.font_scale,
        );

        let mut strip = row()
            .key("lock-top-status-strip")
            .items_center()
            .gap(12.0)
            .px(14.0)
            .py(7.0)
            .radius(pill_radius)
            .fill(pal.pill_bg)
            .border(1.0, pal.pill_border);

        if let Some(media) = Self::media_pill(state, pal, label_style, pstyle) {
            strip = strip
                .child(media)
                .child(Self::status_divider(pal.pill_border));
        }
        // XKB keyboard layout badge.
        let layout_badge = if state.xkb_layout.trim().is_empty() {
            "US"
        } else {
            state.xkb_layout.trim()
        };
        strip = strip.child(
            row()
                .key("lock-xkb-badge")
                .items_center()
                .gap(6.0)
                .child(icon_el(IconName::Keyboard, 14.0, pal.pill_muted_ink))
                .child(text(layout_badge).font(label_style).color(pal.pill_ink)),
        );

        // Battery pill (strictly hidden on desktops when `!battery.is_present`).
        if state.battery.is_present {
            strip = strip.child(Self::status_divider(pal.pill_border));
            strip = strip.child(Self::battery_pill(state, pal, label_style));
        }

        strip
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
        let truncated = truncate_label(&raw_label, MAX_MEDIA_LABEL_CHARS);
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
                .child(text(truncated).font(label_style).color(pal.pill_ink)),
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

    fn status_divider(color: Color) -> El {
        el().w(1.0).h(12.0).fill(color)
    }

    fn build_hero_clock(
        state: &LockSurfaceState,
        pal: &LockScreenPalette,
        pstyle: PanelStyle,
    ) -> El {
        let clock_style = scale_text_style(
            TextStyle::new(72.0, 600.0).family(Family::Mono).lh(78.0),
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

    fn build_auth_card(
        state: &LockSurfaceState,
        look: &KylverLook,
        pal: &LockScreenPalette,
        pstyle: PanelStyle,
    ) -> El {
        let card_radius = resolve_panel_radius(look.round(14.0), pstyle.corner_radius);
        let inner_radius = resolve_panel_radius(
            look.concentric_round(14.0, 10.0).max(look.round(8.0)),
            pstyle.corner_radius,
        );
        let pill_radius = resolve_pill_radius(999.0, pstyle.corner_radius);

        let user_row = Self::build_user_identity_row(state, look, pal, pstyle);
        let style = AuthCardStyle {
            look,
            pal,
            pstyle,
            inner_radius,
        };
        let password_field = Self::build_password_field(state, &style);

        let mut children: Vec<El> = vec![user_row, password_field];

        if state.caps_lock {
            children.push(Self::caps_badge(pal, pstyle, pill_radius));
        }
        if let Some(err_msg) = state.error_message.as_deref() {
            children.push(Self::error_banner(state, err_msg, &style));
        }

        // `panel_card_frame_with_effects` already applies `14.0 px` outer padding; adding `6.0 px`
        // here yields a clean `20.0 px` total visual inset (`380.0 px` usable field width).
        let card_body = col().w_full().padding(6.0).gap(14.0).children(children);

        let card = panel_card_frame_with_effects(
            "lock-auth-card",
            "Session lock authentication",
            AUTH_CARD_WIDTH,
            card_radius,
            1.0,
            look,
            Some(&look.effects),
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

    fn caps_badge(pal: &LockScreenPalette, pstyle: PanelStyle, pill_radius: f32) -> El {
        let caps_style = scale_text_style(
            TextStyle::new(12.0, 600.0).family(Family::Sans).lh(16.0),
            pstyle.font_scale,
        );
        let caps_pill = row()
            .key("lock-caps-lock-badge")
            .items_center()
            .gap(6.0)
            .px(10.0)
            .py(5.0)
            .radius(pill_radius)
            .fill(pal.warning_bg)
            .border(1.0, pal.warning_border)
            .child(icon_el(IconName::Warning, 13.0, pal.warning_ink))
            .child(
                text("Caps Lock is on")
                    .font(caps_style)
                    .color(pal.warning_ink),
            );
        row().w_full().justify_start().child(caps_pill)
    }

    fn error_banner(state: &LockSurfaceState, err_msg: &str, style: &AuthCardStyle<'_>) -> El {
        let (pal, pstyle, inner_radius) = (style.pal, style.pstyle, style.inner_radius);
        let err_style = scale_text_style(
            TextStyle::new(12.0, 500.0).family(Family::Sans).lh(16.0),
            pstyle.font_scale,
        );
        let mut banner = row()
            .key("lock-error-banner")
            .w_full()
            .items_center()
            .gap(8.0)
            .px(12.0)
            .py(8.0)
            .radius(inner_radius)
            .fill(pal.error_bg)
            .border(1.0, pal.error_border)
            .child(icon_el(IconName::Error, 15.0, pal.error_ink))
            .child(text(err_msg).font(err_style).color(pal.error_ink).grow(1.0));
        if state.failed_attempts > 1 {
            banner = banner.child(
                text(format!("×{}", state.failed_attempts))
                    .font(err_style)
                    .color(pal.error_ink),
            );
        }
        banner
    }

    fn build_user_identity_row(
        state: &LockSurfaceState,
        look: &KylverLook,
        pal: &LockScreenPalette,
        pstyle: PanelStyle,
    ) -> El {
        let avatar_radius = resolve_pill_radius(AVATAR_SIZE_PX * 0.5, pstyle.corner_radius);
        let initials_style = scale_text_style(
            TextStyle::new(20.0, 600.0).family(Family::Mono).lh(24.0),
            pstyle.font_scale,
        );
        // Always paint the accent-tinted initials base underneath any optional `pixels_fit`
        // avatar overlay so `kylver_rune_surface_v1` never renders an empty circle.
        let mut avatar_el = el()
            .key("lock-user-avatar-initials")
            .size(AVATAR_SIZE_PX, AVATAR_SIZE_PX)
            .radius(avatar_radius)
            .fill(pal.avatar_bg)
            .border(1.0, pal.submit_border)
            .center()
            .child(
                text(state.user_initials())
                    .font(initials_style)
                    .color(pal.avatar_ink),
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
            .child(avatar_el)
            .child(
                col()
                    .gap(2.0)
                    .grow(1.0)
                    .child(text(display).font(name_style).color(look.text_strong))
                    .child(
                        text(format!("{}@{}", state.username, state.hostname))
                            .font(host_style)
                            .color(look.text_muted),
                    ),
            )
            .child(icon_el(IconName::Lock, 16.0, look.text_muted))
    }

    fn build_password_field(state: &LockSurfaceState, style: &AuthCardStyle<'_>) -> El {
        let pal = style.pal;
        let dot_count = state.displayed_dot_count().min(MAX_DISPLAYED_PASSWORD_DOTS);
        let border_color = if state.error_message.is_some() {
            pal.field_error_border
        } else {
            pal.field_border
        };

        let input_content = Self::password_content(state, style, dot_count);
        let submit_btn = Self::submit_button(state, style);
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
            .border(1.5, border_color)
            .child(input_content)
            .child(submit_btn)
    }

    fn password_caret(look: &KylverLook) -> El {
        el().key("lock-password-caret")
            .w(PASSWORD_CARET_WIDTH_PX)
            .h(18.0)
            .radius(1.0)
            .fill(look.accent)
    }

    fn password_content(
        state: &LockSurfaceState,
        style: &AuthCardStyle<'_>,
        dot_count: usize,
    ) -> El {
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
        let mut input_content = row()
            .key("lock-password-content")
            .items_center()
            .gap(content_gap)
            .grow(1.0)
            .min_w(0.0)
            .clip_rounded(0.0);
        if state.verifying {
            input_content = input_content
                .child(icon_el(IconName::Clock, 15.0, pal.field_placeholder_ink))
                .child(
                    text("Verifying...")
                        .font(text_style)
                        .color(pal.field_placeholder_ink),
                );
        } else if dot_count == 0 {
            input_content = input_content.child(Self::password_caret(look)).child(
                text("Enter password")
                    .font(text_style)
                    .color(pal.field_placeholder_ink),
            );
        } else {
            let dot_radius = resolve_pill_radius(PASSWORD_DOT_SIZE_PX * 0.5, pstyle.corner_radius);
            for _ in 0..dot_count {
                input_content = input_content.child(
                    el().size(PASSWORD_DOT_SIZE_PX, PASSWORD_DOT_SIZE_PX)
                        .radius(dot_radius)
                        .fill(pal.field_ink),
                );
            }
            input_content = input_content.child(Self::password_caret(look));
        }
        input_content
    }

    fn submit_button(state: &LockSurfaceState, style: &AuthCardStyle<'_>) -> El {
        let (look, pal, pstyle) = (style.look, style.pal, style.pstyle);
        let btn_radius = resolve_panel_radius(look.round(6.0), pstyle.corner_radius);
        let mut submit_btn = el()
            .key("lock-submit-button")
            .size(32.0, 32.0)
            .radius(btn_radius)
            .fill(pal.submit_bg)
            .border(1.0, pal.submit_border)
            .center()
            .child(icon_el(
                if state.verifying {
                    IconName::Clock
                } else {
                    IconName::ArrowRight
                },
                16.0,
                pal.submit_ink,
            ));

        if !state.verifying {
            submit_btn = submit_btn
                .hover_fill(pal.submit_hover)
                .press_fill(pal.submit_press)
                .press_scale(0.96)
                .cursor(Cursor::Pointer)
                .on_press(|s: &mut LockSurfaceState| {
                    s.push_action(LockUiAction::SubmitPassword);
                });
        }
        submit_btn
    }

    fn build_power_pills(
        state: &LockSurfaceState,
        pal: &LockScreenPalette,
        pstyle: PanelStyle,
    ) -> El {
        let actions = [
            (LockPowerAction::Suspend, IconName::Moon),
            (LockPowerAction::Reboot, IconName::Refresh),
            (LockPowerAction::Shutdown, IconName::Power),
        ];

        let pill_radius = resolve_pill_radius(999.0, pstyle.corner_radius);
        let pill_text_style = scale_text_style(
            TextStyle::new(12.0, 500.0).family(Family::Sans).lh(16.0),
            pstyle.font_scale,
        );

        let mut container = row().key("lock-power-pills").items_center().gap(10.0);

        for (action, icon_name) in actions {
            let armed = state.pending_power_confirm == Some(action);
            let label = if armed {
                action.confirm_label()
            } else {
                action.label()
            };
            let (bg, hover, press, border, ink) = if armed {
                (
                    pal.confirm_bg,
                    pal.confirm_hover,
                    pal.confirm_press,
                    pal.confirm_border,
                    pal.confirm_ink,
                )
            } else {
                (
                    pal.pill_bg,
                    pal.pill_hover,
                    pal.pill_press,
                    pal.pill_border,
                    pal.pill_ink,
                )
            };

            let key_name = match action {
                LockPowerAction::Suspend => "lock-power-suspend",
                LockPowerAction::Reboot => "lock-power-reboot",
                LockPowerAction::Shutdown => "lock-power-shutdown",
            };

            let pill = row()
                .key(key_name)
                .items_center()
                .gap(7.0)
                .px(14.0)
                .py(8.0)
                .radius(pill_radius)
                .fill(bg)
                .hover_fill(hover)
                .press_fill(press)
                .press_scale(0.97)
                .border(1.0, border)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut LockSurfaceState| {
                    s.push_action(LockUiAction::PowerTap(action));
                })
                .child(icon_el(icon_name, 14.0, ink))
                .child(text(label).font(pill_text_style).color(ink));

            container = container.child(pill);
        }

        container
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

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_services::{BatterySnapshot, BatteryState, preset_by_name};
    use kylver_shell_core::{CpuPanelRuntime, LockMediaInfo, LockRuntimeConfig};

    fn sample_state(tokens: SemanticTokens, is_primary: bool) -> LockSurfaceState {
        let cfg = LockRuntimeConfig {
            tokens,
            username: "alice".to_owned(),
            display_name: "Alice Lovelace".to_owned(),
            hostname: "kylver-box".to_owned(),
            battery: BatterySnapshot {
                is_present: true,
                percentage: 82.0,
                state: BatteryState::Discharging,
                ..BatterySnapshot::default()
            },
            media: Some(LockMediaInfo {
                title: "Midnight City".to_owned(),
                artist: "M83".to_owned(),
                playing: true,
                can_go_previous: true,
                can_go_next: true,
                can_play: true,
                can_pause: true,
                can_control: true,
            }),
            ..LockRuntimeConfig::default()
        };
        LockSurfaceState::new(1, "eDP-1".to_owned(), 1920, 1080, is_primary, &cfg, None)
    }

    #[test]
    fn dark_and_light_palettes_meet_wcag_3_to_1_contrast() {
        let presets = ["kylver-dark", "kylver-light", "tokyo-night", "nord"];
        for slug in presets {
            let tokens = preset_by_name(slug).expect("bundled preset exists");
            let look = KylverLook::from_tokens(&tokens);
            let pal = LockScreenPalette::from_look(&look);

            let check = |label: &str, ink: Color, surface: Color, backdrop: Color| {
                let bg = composite_srgb_over(surface, backdrop);
                let ratio = linear_contrast_ratio(ink, bg);
                assert!(
                    ratio >= MIN_LOCK_CONTRAST_RATIO,
                    "preset `{slug}` {label} contrast {ratio:.2}:1 < {MIN_LOCK_CONTRAST_RATIO:.1}:1"
                );
            };

            check(
                "hero_clock",
                pal.hero_clock_ink,
                Color::TRANSPARENT,
                pal.effective_backdrop,
            );
            check(
                "hero_date",
                pal.hero_date_ink,
                Color::TRANSPARENT,
                pal.effective_backdrop,
            );
            check(
                "pill_ink",
                pal.pill_ink,
                pal.pill_bg,
                pal.effective_backdrop,
            );
            check(
                "pill_muted",
                pal.pill_muted_ink,
                pal.pill_bg,
                pal.effective_backdrop,
            );
            check("field_ink", pal.field_ink, pal.field_bg, pal.card_bg);
            check(
                "field_placeholder",
                pal.field_placeholder_ink,
                pal.field_bg,
                pal.card_bg,
            );
            check("avatar_ink", pal.avatar_ink, pal.avatar_bg, pal.card_bg);
            check("submit_ink", pal.submit_ink, pal.submit_bg, pal.field_bg);
            check("warning_ink", pal.warning_ink, pal.warning_bg, pal.card_bg);
            check("error_ink", pal.error_ink, pal.error_bg, pal.card_bg);
            check(
                "confirm_ink",
                pal.confirm_ink,
                pal.confirm_bg,
                pal.effective_backdrop,
            );
        }
    }

    #[test]
    fn lock_screen_view_renders_primary_and_secondary_in_cpu_runtime() {
        for tokens in [
            SemanticTokens::dark_default(),
            preset_by_name("kylver-light").expect("kylver-light preset"),
        ] {
            // Primary output with dots, Caps Lock, error banner, shake, and armed Reboot confirm.
            let mut primary_state = sample_state(tokens.clone(), true);
            primary_state.password_dot_count = 48; // exceeds cap -> clamped to 32 dots
            primary_state.caps_lock = true;
            primary_state.error_message = Some("Account locked due to 3 failed logins.".to_owned());
            primary_state.failed_attempts = 3;
            primary_state.shake_offset_x = -8.5;
            primary_state.pending_power_confirm = Some(LockPowerAction::Reboot);

            let mut primary_rt = CpuPanelRuntime::new(
                "test-lock-primary",
                primary_state,
                lock_screen_view,
                (1920.0, 1080.0),
                1.0,
            )
            .expect("create primary lock runtime");

            let meta = primary_rt
                .step_frame(0.016, PanelGlassSpec::default())
                .expect("step primary frame")
                .expect("primary frame committed");
            assert!(
                meta.instance_count > 10,
                "primary lock frame must emit Rune instances"
            );

            // Secondary output (no auth card, no power pills) renders fewer instances cleanly.
            let secondary_state = sample_state(tokens, false);
            let mut secondary_rt = CpuPanelRuntime::new(
                "test-lock-secondary",
                secondary_state,
                lock_screen_view,
                (1920.0, 1080.0),
                1.0,
            )
            .expect("create secondary lock runtime");
            let sec_meta = secondary_rt
                .step_frame(0.016, PanelGlassSpec::default())
                .expect("step secondary frame")
                .expect("secondary frame committed");
            assert!(sec_meta.instance_count > 0);
            assert!(
                sec_meta.instance_count < meta.instance_count,
                "secondary output should omit auth card and power pills"
            );
        }
    }

    #[test]
    fn battery_pill_hidden_when_desktop_has_no_battery() {
        let mut with_bat = sample_state(SemanticTokens::dark_default(), false);
        with_bat.battery.is_present = true;
        let mut rt_with = CpuPanelRuntime::new(
            "test-bat-on",
            with_bat,
            lock_screen_view,
            (1280.0, 720.0),
            1.0,
        )
        .expect("rt with battery");
        let m_with = rt_with
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step")
            .expect("meta");

        let mut without_bat = sample_state(SemanticTokens::dark_default(), false);
        without_bat.battery.is_present = false;
        let mut rt_without = CpuPanelRuntime::new(
            "test-bat-off",
            without_bat,
            lock_screen_view,
            (1280.0, 720.0),
            1.0,
        )
        .expect("rt without battery");
        let m_without = rt_without
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step")
            .expect("meta");

        assert!(
            m_without.instance_count < m_with.instance_count,
            "hiding battery pill when !is_present must omit battery instances"
        );
    }

    #[test]
    fn power_pill_inline_confirm_label_changes_when_armed() {
        assert_eq!(LockPowerAction::Reboot.label(), "Reboot");
        assert_eq!(
            LockPowerAction::Reboot.confirm_label(),
            "Click again to reboot"
        );
        assert_eq!(LockPowerAction::Shutdown.label(), "Shutdown");
        assert_eq!(
            LockPowerAction::Shutdown.confirm_label(),
            "Click again to shut down"
        );
        assert_eq!(truncate_label("Short", 40), "Short");
        assert_eq!(truncate_label("0123456789", 5), "0123…");
    }

    #[test]
    fn wallpaper_and_avatar_preserve_opaque_gradient_and_initials_bases() {
        use kylver_shell_core::RgbaImageBuffer;
        use std::sync::Arc;

        for slug in ["kylver-dark", "kylver-light"] {
            let tokens = preset_by_name(slug).expect("preset");
            let look = KylverLook::from_tokens(&tokens);
            let pal = LockScreenPalette::from_look(&look);

            // Even if `pixels_fit` renders transparent over `kylver_rune_surface_v1`, the scrim
            // composited over the opaque gradient base must retain >= 3.0:1 WCAG contrast!
            let fallback_scrim_bg = composite_srgb_over(pal.wallpaper_scrim, pal.gradient_top);
            assert!(
                linear_contrast_ratio(pal.hero_clock_ink, fallback_scrim_bg)
                    >= MIN_LOCK_CONTRAST_RATIO,
                "{slug}: hero clock contrast over scrim+gradient fell below 3.0:1"
            );
            assert!(
                linear_contrast_ratio(pal.hero_date_ink, fallback_scrim_bg)
                    >= MIN_LOCK_CONTRAST_RATIO,
                "{slug}: hero date contrast over scrim+gradient fell below 3.0:1"
            );

            let mut state = sample_state(tokens, true);
            let wp = Arc::new(RgbaImageBuffer {
                width: 4,
                height: 4,
                rgba: vec![120; 4 * 4 * 4],
            });
            state.set_wallpaper(Some(wp));
            let av = Arc::new(RgbaImageBuffer {
                width: 4,
                height: 4,
                rgba: vec![200; 4 * 4 * 4],
            });
            state.avatar_pixels = Some(av.to_rune_pixels());
            state.avatar = Some(av);

            let mut rt = CpuPanelRuntime::new(
                "test-opaque-bases",
                state,
                lock_screen_view,
                (1280.0, 720.0),
                1.0,
            )
            .expect("create runtime");
            let meta = rt
                .step_frame(0.016, PanelGlassSpec::default())
                .expect("step")
                .expect("meta");
            assert!(meta.instance_count > 10);

            // Verify both base elements and overlay elements exist in the laid-out tree.
            assert!(rt.runtime().find("lock-backdrop").is_some());
            assert!(rt.runtime().find("lock-wallpaper-image").is_some());
            assert!(rt.runtime().find("lock-wallpaper-scrim").is_some());
            assert!(rt.runtime().find("lock-user-avatar-initials").is_some());
            assert!(rt.runtime().find("lock-user-avatar-image").is_some());
        }
    }

    #[test]
    fn max_32_password_dots_fit_inside_field_without_colliding_with_submit_button() {
        // Exact layout budget: 420 card - 28 frame pad - 12 body pad = 380 field width;
        // minus 12 pl - 6 pr - 8 gap - 32 submit button - 3 border = 319 px content budget.
        let required_dots_width = (MAX_DISPLAYED_PASSWORD_DOTS as f32) * PASSWORD_DOT_SIZE_PX
            + (MAX_DISPLAYED_PASSWORD_DOTS as f32) * PASSWORD_DOT_GAP_PX
            + PASSWORD_CARET_WIDTH_PX;
        assert!(
            required_dots_width <= 319.0,
            "32 dots + caret ({required_dots_width:.1} px) exceed 319 px field content width"
        );

        let mut state = sample_state(SemanticTokens::dark_default(), true);
        state.password_dot_count = MAX_DISPLAYED_PASSWORD_DOTS;
        let mut rt = CpuPanelRuntime::new(
            "test-32-dots",
            state,
            lock_screen_view,
            (1280.0, 720.0),
            1.0,
        )
        .expect("create runtime");
        let _ = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step 32-dot frame");

        let (caret_x, _) = rt
            .runtime()
            .find("lock-password-caret")
            .expect("caret must be laid out");
        let (submit_x, _) = rt
            .runtime()
            .find("lock-submit-button")
            .expect("submit button must be laid out");
        // Submit button is 32 px wide (left edge = submit_x - 16); caret center must remain
        // strictly left of the submit button's left edge.
        assert!(
            caret_x + PASSWORD_CARET_WIDTH_PX * 0.5 < submit_x - 16.0,
            "caret center ({caret_x:.1}) collided with submit button (center {submit_x:.1})"
        );
    }

    #[test]
    fn pointer_clicks_dispatch_submit_power_tap_and_backdrop_dismiss() {
        use rune::PointerButton;

        let mut state = sample_state(SemanticTokens::dark_default(), true);
        state.password_dot_count = 4;
        let mut rt =
            CpuPanelRuntime::new("test-clicks", state, lock_screen_view, (1280.0, 720.0), 1.0)
                .expect("create runtime");
        let _ = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("initial layout");

        let click_at = |rt: &mut CpuPanelRuntime<LockSurfaceState>, x: f32, y: f32| {
            rt.pointer_move(x, y);
            rt.pointer_button(x, y, PointerButton::Primary, true);
            rt.pointer_button(x, y, PointerButton::Primary, false);
            let _ = rt
                .step_frame(0.016, PanelGlassSpec::default())
                .expect("step after click");
            rt.inspect_state(LockSurfaceState::drain_actions)
        };

        // 1. Clicking inline submit arrow queues SubmitPassword.
        let (sx, sy) = rt
            .runtime()
            .find("lock-submit-button")
            .expect("submit button laid out");
        assert_eq!(
            click_at(&mut rt, sx, sy),
            vec![LockUiAction::SubmitPassword]
        );

        // 2. Clicking Reboot pill queues PowerTap(Reboot), then arming + clicking backdrop
        //    queues DismissPowerConfirm.
        let (rx, ry) = rt
            .runtime()
            .find("lock-power-reboot")
            .expect("reboot pill laid out");
        assert_eq!(
            click_at(&mut rt, rx, ry),
            vec![LockUiAction::PowerTap(LockPowerAction::Reboot)]
        );

        rt.update_state(|s, _| {
            s.pending_power_confirm = Some(LockPowerAction::Reboot);
            true
        });
        let _ = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step armed state");

        // Second tap on Reboot pill while armed also dispatches PowerTap(Reboot).
        let (rx2, ry2) = rt
            .runtime()
            .find("lock-power-reboot")
            .expect("armed reboot pill laid out");
        assert_eq!(
            click_at(&mut rt, rx2, ry2),
            vec![LockUiAction::PowerTap(LockPowerAction::Reboot)]
        );

        // Clicking open backdrop area cancels armed confirmation.
        assert_eq!(
            click_at(&mut rt, 40.0, 40.0),
            vec![LockUiAction::DismissPowerConfirm]
        );
    }

    #[test]
    fn lock_screen_glyphs_rasterize_into_cpu_r8_atlas_for_primary_and_secondary_outputs() {
        use rune::FontSmoothing;
        use rune::render::Kind;

        let font_setup = lock_screen_font_setup();

        for is_primary in [true, false] {
            let mut state = sample_state(SemanticTokens::dark_default(), is_primary);
            state.caps_lock = true;
            state.error_message = Some("Authentication failed".to_owned());
            state.failed_attempts = 2;
            state.pending_power_confirm = Some(LockPowerAction::Shutdown);

            let mut rt = CpuPanelRuntime::new(
                if is_primary {
                    "test-lock-glyphs-primary"
                } else {
                    "test-lock-glyphs-secondary"
                },
                state,
                lock_screen_view,
                (1280.0, 720.0),
                1.0,
            )
            .expect("create lock runtime");
            font_setup(rt.runtime_mut(), &SemanticTokens::dark_default());
            assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

            let meta = rt
                .step_frame(0.0, PanelGlassSpec::default())
                .expect("step initial lock frame")
                .expect("initial frame committed");

            assert!(
                meta.atlas_dirty_y_end > meta.atlas_dirty_y_start,
                "initial lock frame (is_primary={is_primary}) must upload dirty R8 glyph atlas rows"
            );
            assert!(
                rt.has_frame_in_flight(),
                "step_frame must mark frame in flight until frame_done arrives"
            );

            let glyph_instances: Vec<_> = rt
                .instances()
                .iter()
                .filter(|inst| inst.kind() == Some(Kind::Glyph))
                .collect();
            assert!(
                glyph_instances.len() >= if is_primary { 40 } else { 10 },
                "expected lock screen glyph instances (is_primary={is_primary}), got {}",
                glyph_instances.len()
            );

            assert_uploaded_glyphs(&rt, &meta, &glyph_instances);
        }
    }

    fn assert_uploaded_glyphs(
        rt: &CpuPanelRuntime<LockSurfaceState>,
        meta: &kylver_protocol::shm_ring::FrameCommitMeta,
        glyph_instances: &[&rune::render::Instance],
    ) {
        use kylver_protocol::shm_ring::ShmRingReader;
        use rune::text::ATLAS_SIZE;
        // Read back the uploaded R8 atlas band directly from the memfd ring slot and verify
        // every glyph instance uses page-0 CPU bitmap masks within the uploaded row range.
        let reader = ShmRingReader::from_fd(
            rt.try_clone_ring_fd().expect("clone ring fd"),
            rt.ring_byte_size() as usize,
        )
        .expect("open ShmRingReader");
        let mut atlas_band = Vec::new();
        reader
            .read_slot_atlas_rows(
                meta.slot_idx as usize,
                meta.atlas_dirty_y_start,
                meta.atlas_dirty_y_end,
                &mut atlas_band,
            )
            .expect("read uploaded R8 atlas rows");
        let non_zero_texels = atlas_band.iter().filter(|&&b| b > 0).count();
        assert!(
            non_zero_texels > 500,
            "uploaded lock screen R8 glyph atlas must contain substantial glyph coverage (got {non_zero_texels} non-zero texels)"
        );

        for glyph in glyph_instances {
            assert_eq!(
                glyph.radii[3], 0.0,
                "FontSmoothing::Off lock glyphs must not emit GPU outline-only records"
            );
            assert_eq!(
                glyph.params[2], 0.0,
                "lock screen glyphs must reside on page 0 of the transported R8 atlas"
            );
            let uv_y = glyph.uv[1].max(0.0) as u32;
            let span_h = if glyph.uv[3] > 0.0 {
                glyph.uv[3]
            } else {
                glyph.rect[3]
            }
            .ceil() as u32;
            assert!(
                uv_y >= meta.atlas_dirty_y_start
                    && uv_y.saturating_add(span_h) <= meta.atlas_dirty_y_end.min(ATLAS_SIZE),
                "glyph UV rows {uv_y}..{} fall outside uploaded dirty band {}..{}",
                uv_y.saturating_add(span_h),
                meta.atlas_dirty_y_start,
                meta.atlas_dirty_y_end
            );
        }
    }

    #[test]
    fn lock_screen_4k_and_ultrawide_blurred_wallpaper_keeps_rune_ring_compact() {
        use image::{ImageBuffer, Rgba};
        use kylver_shell_core::{
            CpuPanelRuntime, MAX_BLURRED_WALLPAPER_HEIGHT, MAX_BLURRED_WALLPAPER_WIDTH,
            WallpaperBackdrop,
        };
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("tempdir");
        let wall_path = tmp.path().join("still-4k.png");
        let img = ImageBuffer::from_fn(320, 180, |x, y| {
            Rgba([((x * 255) / 320) as u8, ((y * 255) / 180) as u8, 180, 255])
        });
        img.save(&wall_path).expect("save wallpaper png");

        let mut backdrop = WallpaperBackdrop::from_path(Some(wall_path));
        assert!(backdrop.is_loaded());

        for (out_w, out_h) in [(3840_u32, 2160_u32), (5120_u32, 1440_u32)] {
            let prepared = backdrop
                .get_or_prepare(out_w, out_h)
                .expect("prepared blurred wallpaper");
            assert!(
                prepared.width <= MAX_BLURRED_WALLPAPER_WIDTH
                    && prepared.height <= MAX_BLURRED_WALLPAPER_HEIGHT,
                "blurred wallpaper for {out_w}x{out_h} must stay <= 480x270, got {}x{}",
                prepared.width,
                prepared.height
            );
            assert!(
                prepared.rgba.len() < 1024 * 1024,
                "blurred wallpaper for {out_w}x{out_h} must stay < 1 MiB, got {} bytes",
                prepared.rgba.len()
            );

            let mut state = sample_state(SemanticTokens::dark_default(), true);
            state.width = out_w;
            state.height = out_h;
            state.set_wallpaper(Some(prepared));

            let mut rt = CpuPanelRuntime::new(
                format!("lock-4k-{out_w}x{out_h}"),
                state,
                lock_screen_view,
                (out_w as f32, out_h as f32),
                1.0,
            )
            .expect("create 4K lock runtime");
            let meta = rt
                .step_frame(0.016, PanelGlassSpec::default())
                .expect("step 4K lock frame")
                .expect("frame meta");

            assert_compact_wallpaper_ring(&rt, meta.slot_idx as usize);
        }
    }

    fn assert_compact_wallpaper_ring(rt: &CpuPanelRuntime<LockSurfaceState>, slot_idx: usize) {
        use kylver_protocol::shm_ring::ShmRingReader;
        // Double-buffered v2 ring must stay compact (<= 4 MiB image region per slot, <= 24 MiB
        // total; ~17 MiB with Rune's shelf-packed atlas page vs the 73 MiB 4K ring).
        assert!(
            rt.ring_layout().image_region_bytes() <= 4 * 1024 * 1024,
            "4K/ultrawide blurred lock image region must stay <= 4 MiB per slot, got {} bytes",
            rt.ring_layout().image_region_bytes()
        );
        assert!(
            (rt.ring_byte_size() as usize) <= 24 * 1024 * 1024,
            "4K/ultrawide blurred lock ring must stay <= 24 MiB, got {} bytes",
            rt.ring_byte_size()
        );

        let reader = ShmRingReader::from_fd(
            rt.try_clone_ring_fd().expect("clone ring fd"),
            rt.ring_byte_size() as usize,
        )
        .expect("open ShmRingReader");
        let delta = reader
            .read_slot_image_delta(slot_idx)
            .expect("read image delta")
            .expect("v2 ring must contain image delta");
        assert!(
            delta
                .updates
                .iter()
                .any(|u| u.active && !u.rgba.is_empty() && u.rgba.len() <= 4 * 1024 * 1024),
            "expected active compact blurred wallpaper page (<= 4 MiB) in ImageAtlasDelta, got {:?}",
            delta
                .updates
                .iter()
                .map(|u| (u.active, u.width, u.height, u.rgba.len()))
                .collect::<Vec<_>>()
        );
    }

    fn render_lock_rt(name: &str, state: LockSurfaceState) -> CpuPanelRuntime<LockSurfaceState> {
        let mut rt = CpuPanelRuntime::new(name, state, lock_screen_view, (1280.0, 720.0), 1.0)
            .expect("create runtime");
        let _ = rt.step_frame(0.0, PanelGlassSpec::default()).expect("step");
        rt
    }

    fn click_control(rt: &mut CpuPanelRuntime<LockSurfaceState>, key: &str) -> Vec<LockUiAction> {
        use rune::PointerButton;

        let (x, y) = rt.runtime().find(key).expect("button laid out");
        rt.pointer_move(x, y);
        rt.pointer_button(x, y, PointerButton::Primary, true);
        rt.pointer_button(x, y, PointerButton::Primary, false);
        let _ = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step after click");
        rt.inspect_state(LockSurfaceState::drain_actions)
    }

    fn update_media(
        rt: &mut CpuPanelRuntime<LockSurfaceState>,
        mutate: impl FnOnce(&mut LockMediaInfo),
    ) {
        rt.update_state(|s, _| {
            if let Some(m) = s.media.as_mut() {
                mutate(m);
            }
            true
        });
        let _ = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step media update");
    }

    #[test]
    fn media_controls_visibility_and_switch_disabled() {
        use kylver_services::LockConfig;

        let active_rt = render_lock_rt(
            "test-media-on",
            sample_state(SemanticTokens::dark_default(), true),
        );
        for key in [
            "lock-media-pill",
            "lock-media-prev",
            "lock-media-play-pause",
            "lock-media-next",
        ] {
            assert!(active_rt.runtime().find(key).is_some(), "missing `{key}`");
        }

        let mut no_player_state = sample_state(SemanticTokens::dark_default(), true);
        no_player_state.media = None;
        let no_player_rt = render_lock_rt("test-media-no-player", no_player_state);
        assert!(no_player_rt.runtime().find("lock-media-pill").is_none());

        let disabled_cfg = LockRuntimeConfig {
            lock_config: LockConfig {
                show_media_widget: false,
                ..LockConfig::default()
            },
            media: Some(LockMediaInfo {
                title: "Midnight City".to_owned(),
                artist: "M83".to_owned(),
                playing: true,
                can_go_previous: true,
                can_go_next: true,
                can_play: true,
                can_pause: true,
                can_control: true,
            }),
            ..LockRuntimeConfig::default()
        };
        let disabled_state =
            LockSurfaceState::new(1, "eDP-1".to_owned(), 1280, 720, true, &disabled_cfg, None);
        let disabled_rt = render_lock_rt("test-media-switch-off", disabled_state);
        assert!(disabled_rt.runtime().find("lock-media-pill").is_none());
    }

    #[test]
    fn media_controls_dispatch_and_respect_capabilities() {
        let mut rt = render_lock_rt(
            "test-media-actions",
            sample_state(SemanticTokens::dark_default(), true),
        );
        assert_eq!(
            click_control(&mut rt, "lock-media-prev"),
            vec![LockUiAction::MediaCommand(LockMediaCommand::Previous)]
        );
        assert_eq!(
            click_control(&mut rt, "lock-media-play-pause"),
            vec![LockUiAction::MediaCommand(LockMediaCommand::PlayPause)]
        );
        assert_eq!(
            click_control(&mut rt, "lock-media-next"),
            vec![LockUiAction::MediaCommand(LockMediaCommand::Next)]
        );

        update_media(&mut rt, |m| {
            m.can_go_previous = false;
            m.can_pause = false;
            m.can_go_next = false;
        });
        for key in [
            "lock-media-prev",
            "lock-media-play-pause",
            "lock-media-next",
        ] {
            assert!(
                click_control(&mut rt, key).is_empty(),
                "disabled button `{key}` must not dispatch actions"
            );
        }

        update_media(&mut rt, |m| {
            m.playing = false;
            m.can_play = true;
            m.can_control = true;
        });
        assert_eq!(
            click_control(&mut rt, "lock-media-play-pause"),
            vec![LockUiAction::MediaCommand(LockMediaCommand::PlayPause)]
        );

        update_media(&mut rt, |m| m.can_control = false);
        assert!(click_control(&mut rt, "lock-media-play-pause").is_empty());
    }
}
