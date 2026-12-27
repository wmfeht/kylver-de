// SPDX-License-Identifier: MIT

use std::sync::Arc;

use image::{ImageBuffer, Rgba};
use kylver_kit::look::KylverLook;
use kylver_protocol::shm_ring::{FrameCommitMeta, PanelGlassSpec, ShmRingReader};
use kylver_services::{BatterySnapshot, BatteryState, LockConfig, preset_by_name};
use kylver_shell_core::{
    CpuPanelRuntime, LockMediaCommand, LockMediaInfo, LockPowerAction, LockRuntimeConfig,
    LockSurfaceState, LockUiAction, MAX_BLURRED_WALLPAPER_HEIGHT, MAX_BLURRED_WALLPAPER_WIDTH,
    MAX_DISPLAYED_PASSWORD_DOTS, RgbaImageBuffer, WallpaperBackdrop,
};
use kylver_tokens::SemanticTokens;
use rune::render::{Instance, Kind};
use rune::text::ATLAS_SIZE;
use rune::{Color, FontSmoothing, PointerButton};
use tempfile::TempDir;

use super::card::{
    DEFAULT_ERROR_HINT, PASSWORD_CARET_WIDTH_PX, PASSWORD_DOT_GAP_PX, PASSWORD_DOT_SIZE_PX,
    split_error_message,
};
use super::palette::{MIN_LOCK_TEXT_CONTRAST_RATIO, linear_to_srgb, srgb_to_linear};
use super::{
    LockScreenPalette, MIN_LOCK_CONTRAST_RATIO, composite_srgb_over, linear_contrast_ratio,
    lock_screen_font_setup, lock_screen_view, truncate_label,
};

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
        media: Some(sample_media()),
        ..LockRuntimeConfig::default()
    };
    let mut state =
        LockSurfaceState::new(1, "eDP-1".to_owned(), 1920, 1080, is_primary, &cfg, None);
    state.time_text = "10:42".to_owned();
    state.date_text = "Thursday, December 10".to_owned();
    state
}

fn sample_media() -> LockMediaInfo {
    LockMediaInfo {
        title: "Midnight City".to_owned(),
        artist: "M83".to_owned(),
        playing: true,
        can_go_previous: true,
        can_go_next: true,
        can_play: true,
        can_pause: true,
        can_control: true,
    }
}

fn clean_lock_state(tokens: SemanticTokens, is_primary: bool) -> LockSurfaceState {
    let cfg = LockRuntimeConfig {
        tokens,
        username: "alice".to_owned(),
        display_name: "Alice Lovelace".to_owned(),
        hostname: "kylver-box".to_owned(),
        battery: BatterySnapshot::default(),
        media: None,
        ..LockRuntimeConfig::default()
    };
    let mut state = LockSurfaceState::new(1, "eDP-1".to_owned(), 1280, 720, is_primary, &cfg, None);
    state.time_text = "10:42".to_owned();
    state.date_text = "Thursday, December 10".to_owned();
    state
}

fn element_rect(rt: &CpuPanelRuntime<LockSurfaceState>, key: &str) -> [f32; 4] {
    rt.runtime()
        .elements()
        .iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .map(|el| el.rect)
        .unwrap_or_else(|| panic!("element `{key}` not found"))
}

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    let (ax2, ay2) = (a[0] + a[2], a[1] + a[3]);
    let (bx2, by2) = (b[0] + b[2], b[1] + b[3]);
    a[0] < bx2 - 0.5 && ax2 > b[0] + 0.5 && a[1] < by2 - 0.5 && ay2 > b[1] + 0.5
}

fn assert_no_default_rune_focus_ring(rt: &CpuPanelRuntime<LockSurfaceState>) {
    let target = [
        srgb_to_linear(0x15 as f32 / 255.0),
        srgb_to_linear(0x57 as f32 / 255.0),
        srgb_to_linear(0x9a as f32 / 255.0),
    ];
    for inst in rt.instances() {
        let is_border = inst.params[0] > 0.0 && inst.border[3] > 0.01;
        if !is_border {
            continue;
        }
        let bc = inst.border;
        let matches = (bc[0] - target[0]).abs() < 0.015
            && (bc[1] - target[1]).abs() < 0.015
            && (bc[2] - target[2]).abs() < 0.015;
        assert!(
            !matches,
            "found stray Rune default #15579a focus ring instance at rect {:?}",
            inst.rect
        );
    }
}

fn quantize_srgb_u8(c: Color) -> Color {
    let q = |v: f32| srgb_to_linear((linear_to_srgb(v) * 255.0).round() / 255.0);
    Color {
        r: q(c.r),
        g: q(c.g),
        b: q(c.b),
        a: 1.0,
    }
}

fn assert_min_contrast(slug: &str, pairs: &[(&str, Color, Color, f32)]) {
    for &(label, ink, bg, min_ratio) in pairs {
        let ratio = linear_contrast_ratio(ink, bg);
        assert!(
            ratio >= min_ratio,
            "preset `{slug}` {label} contrast {ratio:.2}:1 < {min_ratio:.1}:1"
        );
        let q_ratio = linear_contrast_ratio(quantize_srgb_u8(ink), quantize_srgb_u8(bg));
        assert!(
            q_ratio >= min_ratio,
            "preset `{slug}` {label} quantized 8-bit sRGB contrast {q_ratio:.3}:1 < {min_ratio:.1}:1"
        );
    }
}

fn assert_backdrop_and_footer_contrast(slug: &str, pal: &LockScreenPalette) {
    let over = composite_srgb_over;
    let t = MIN_LOCK_TEXT_CONTRAST_RATIO;
    let bg = pal.effective_backdrop;
    assert_min_contrast(
        slug,
        &[
            ("hero_clock_top", pal.hero_clock_ink, pal.gradient_top, t),
            (
                "hero_clock_bottom",
                pal.hero_clock_ink,
                pal.gradient_bottom,
                t,
            ),
            ("hero_date", pal.hero_date_ink, pal.gradient_top, t),
            ("pill_ink", pal.pill_ink, over(pal.pill_bg, bg), t),
            ("pill_muted", pal.pill_muted_ink, over(pal.pill_bg, bg), t),
            ("footer_ink", pal.footer_ink, bg, t),
            (
                "footer_hover",
                pal.footer_ink,
                over(pal.footer_hover, bg),
                t,
            ),
            (
                "footer_press",
                pal.footer_ink,
                over(pal.footer_press, bg),
                t,
            ),
            ("confirm_ink", pal.confirm_ink, over(pal.confirm_bg, bg), t),
            (
                "footer_icon",
                pal.footer_icon_ink,
                bg,
                MIN_LOCK_CONTRAST_RATIO,
            ),
        ],
    );
}

fn assert_card_text_contrast(slug: &str, pal: &LockScreenPalette) {
    let over = composite_srgb_over;
    let t = MIN_LOCK_TEXT_CONTRAST_RATIO;
    let c = pal.card_bg;
    let f = over(pal.field_bg, c);
    let s_bg = over(pal.submit_bg, pal.field_bg);
    let s_hov = over(pal.submit_hover, pal.field_bg);
    let s_prs = over(pal.submit_press, pal.field_bg);
    let e = over(pal.error_bg, c);
    assert_min_contrast(
        slug,
        &[
            ("card_title", pal.card_title_ink, c, t),
            ("card_muted", pal.card_muted_ink, c, t),
            ("xkb_ink", pal.xkb_ink, over(pal.xkb_bg, c), t),
            ("field_ink", pal.field_ink, f, t),
            ("field_placeholder", pal.field_placeholder_ink, f, t),
            ("avatar_ink", pal.avatar_ink, over(pal.avatar_bg, c), t),
            ("submit_ink", pal.submit_ink, s_bg, t),
            ("submit_hover", pal.submit_ink, s_hov, t),
            ("submit_press", pal.submit_ink, s_prs, t),
            ("warning_ink", pal.warning_ink, c, t),
            ("error_ink", pal.error_ink, e, t),
            ("error_body_ink", pal.error_body_ink, e, t),
        ],
    );
}

fn assert_card_ui_contrast(slug: &str, pal: &LockScreenPalette) {
    let u = MIN_LOCK_CONTRAST_RATIO;
    let c = pal.card_bg;
    let x = composite_srgb_over(pal.xkb_bg, c);
    assert_min_contrast(
        slug,
        &[
            ("field_border_on_card", pal.field_border, c, u),
            ("field_border_on_field", pal.field_border, pal.field_bg, u),
            ("field_icon", pal.field_icon_ink, pal.field_bg, u),
            ("lock_icon", pal.lock_icon_ink, c, u),
            ("xkb_icon", pal.xkb_icon_ink, x, u),
            ("warning_icon", pal.warning_ink, c, u),
        ],
    );
}

fn assert_preset_contrast(slug: &str) {
    let tokens = preset_by_name(slug).expect("bundled preset exists");
    let look = KylverLook::from_tokens(&tokens);
    let pal = LockScreenPalette::from_look(&look);
    assert_backdrop_and_footer_contrast(slug, &pal);
    assert_card_text_contrast(slug, &pal);
    assert_card_ui_contrast(slug, &pal);
}

#[test]
fn dark_and_light_palettes_meet_wcag_aa_contrast() {
    for slug in ["kylver-dark", "kylver-light", "tokyo-night", "nord"] {
        assert_preset_contrast(slug);
    }
}

fn assert_cues_above_field(rt: &CpuPanelRuntime<LockSurfaceState>, label: &str) {
    let xkb = element_rect(rt, "lock-xkb-badge");
    let caps = element_rect(rt, "lock-caps-lock-badge");
    let field = element_rect(rt, "lock-password-field");
    assert!(!rects_overlap(xkb, caps), "{label}: xkb overlaps caps");
    assert!(
        xkb[1] + xkb[3] <= field[1] + 0.5 && caps[1] + caps[3] <= field[1] + 0.5,
        "{label}: cues must sit above password field"
    );
    assert_no_default_rune_focus_ring(rt);
}

#[test]
fn error_banner_below_field_does_not_displace_layout_or_caps_cues() {
    let mut without_err = clean_lock_state(SemanticTokens::dark_default(), true);
    without_err.caps_lock = true;
    let rt_clean = render_lock_rt("test-cues-clean", without_err);

    let mut with_err = clean_lock_state(SemanticTokens::dark_default(), true);
    with_err.caps_lock = true;
    with_err.error_message =
        Some("Authentication failed. Check your keyboard layout and try again.".to_owned());
    let rt_err = render_lock_rt("test-cues-error", with_err);

    assert_cues_above_field(&rt_clean, "clean");
    assert_cues_above_field(&rt_err, "error");

    let card_clean = element_rect(&rt_clean, "lock-auth-card");
    let card_err = element_rect(&rt_err, "lock-auth-card");
    let field_clean = element_rect(&rt_clean, "lock-password-field");
    let field_err = element_rect(&rt_err, "lock-password-field");
    let banner = element_rect(&rt_err, "lock-error-banner");

    assert!(banner[1] >= field_err[1] + field_err[3]);
    for key in ["lock-xkb-badge", "lock-caps-lock-badge"] {
        let clean_r = element_rect(&rt_clean, key);
        let err_r = element_rect(&rt_err, key);
        assert_eq!(
            err_r[1] - card_err[1],
            clean_r[1] - card_clean[1],
            "{key} vs card"
        );
        assert_eq!(
            field_err[1] - err_r[1],
            field_clean[1] - clean_r[1],
            "{key} vs field"
        );
    }
}

#[test]
fn constrained_narrow_scaled_and_long_text_keep_cues_non_overlapping() {
    let cases = [
        ("narrow-360x640", 360_u32, 640_u32, 12.0_f32, "US"),
        ("short-640x480", 640_u32, 480_u32, 12.0_f32, "US"),
        (
            "long-layout-narrow",
            360_u32,
            640_u32,
            12.0_f32,
            "English (US, intl., with dead keys)",
        ),
        ("scaled-15px", 480_u32, 640_u32, 15.0_f32, "US"),
        (
            "scaled-long-360",
            360_u32,
            640_u32,
            15.0_f32,
            "German (Neo 2, dead keys)",
        ),
    ];
    for (label, w, h, base_size, layout) in cases {
        let mut tokens = SemanticTokens::dark_default();
        tokens.typography.base_size = base_size;
        let mut state = clean_lock_state(tokens, true);
        state.width = w;
        state.height = h;
        state.xkb_layout = layout.to_owned();
        state.display_name = "Alexandria Bartholomew-Lovelace".to_owned();
        state.caps_lock = true;
        state.error_message = Some(
            "Authentication failed. Check your keyboard layout and try again after verifying Caps Lock is disabled."
                .to_owned(),
        );

        let rt = render_lock_at(&format!("test-{label}"), state, (w as f32, h as f32));
        let card = element_rect(&rt, "lock-auth-card");
        let field = element_rect(&rt, "lock-password-field");
        let banner = element_rect(&rt, "lock-error-banner");

        assert!(
            card[0] >= -0.5 && card[0] + card[2] <= w as f32 + 0.5,
            "{label}: {card:?}"
        );
        assert_cues_above_field(&rt, label);
        assert!(
            banner[1] >= field[1] + field[3] - 0.5,
            "{label}: banner above field"
        );
    }
}

fn find_painted_instance(rt: &CpuPanelRuntime<LockSurfaceState>, rect: [f32; 4]) -> &Instance {
    rt.instances()
        .iter()
        .find(|inst| is_matching_painted_rect(inst, rect))
        .unwrap_or_else(|| panic!("painted instance for rect {rect:?} not found"))
}

fn is_matching_painted_rect(inst: &Instance, rect: [f32; 4]) -> bool {
    let same_pos = inst.rect[0] == rect[0] && inst.rect[1] == rect[1];
    let same_size = (inst.rect[2] - rect[2]).abs() < 1.0 && (inst.rect[3] - rect[3]).abs() < 1.0;
    let painted = inst.fill[3] > 0.01 || inst.params[0] > 0.0;
    same_pos && same_size && painted
}

#[test]
fn square_and_rounded_modes_resolve_exact_card_and_control_radii() {
    let keys = [
        "lock-auth-card",
        "lock-user-avatar-initials",
        "lock-xkb-badge",
        "lock-password-field",
        "lock-submit-button",
        "lock-error-banner",
    ];
    for (roundness, expect_zero) in [(0.0_f32, true), (1.0_f32, false)] {
        let mut tokens = SemanticTokens::dark_default();
        tokens.roundness = roundness;
        let mut state = clean_lock_state(tokens, true);
        state.caps_lock = true;
        state.error_message =
            Some("Authentication failed. Check your keyboard layout and try again.".to_owned());

        let rt = render_lock_rt(&format!("test-radius-{roundness}"), state);
        for key in keys {
            let found = find_painted_instance(&rt, element_rect(&rt, key));
            let ok = if expect_zero {
                found.radii == [0.0; 4]
            } else {
                found.radii.iter().all(|&r| r > 0.0)
            };
            assert!(ok, "roundness={roundness} `{key}` radii={:?}", found.radii);
        }
        assert_no_default_rune_focus_ring(&rt);
    }
}

#[test]
fn clean_primary_output_omits_empty_top_strip_and_secondary_keeps_layout_cue() {
    let primary = render_lock_rt(
        "test-clean-primary",
        clean_lock_state(SemanticTokens::dark_default(), true),
    );
    let primary_present = (
        primary.runtime().find("lock-top-status-strip").is_some(),
        primary.runtime().find("lock-xkb-badge").is_some(),
        primary.runtime().find("lock-password-field").is_some(),
    );
    assert_eq!(primary_present, (false, true, true));

    let secondary = render_lock_rt(
        "test-clean-secondary",
        clean_lock_state(SemanticTokens::dark_default(), false),
    );
    let secondary_present = (
        secondary.runtime().find("lock-top-status-strip").is_some(),
        secondary.runtime().find("lock-xkb-badge").is_some(),
        secondary.runtime().find("lock-password-field").is_some(),
        secondary.runtime().find("lock-auth-card").is_some(),
    );
    assert_eq!(secondary_present, (true, true, false, false));
}

#[test]
fn lock_screen_view_renders_primary_and_secondary_in_cpu_runtime() {
    for tokens in [
        SemanticTokens::dark_default(),
        preset_by_name("kylver-light").expect("kylver-light preset"),
    ] {
        let mut primary_state = sample_state(tokens.clone(), true);
        primary_state.password_dot_count = 48;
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
            .expect("step primary")
            .expect("primary committed");
        assert!(meta.instance_count > 10);

        let mut secondary_rt = CpuPanelRuntime::new(
            "test-lock-secondary",
            sample_state(tokens, false),
            lock_screen_view,
            (1920.0, 1080.0),
            1.0,
        )
        .expect("create secondary lock runtime");
        let sec_meta = secondary_rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step secondary")
            .expect("secondary committed");
        assert!(sec_meta.instance_count > 0 && sec_meta.instance_count < meta.instance_count);
    }
}

#[test]
fn battery_pill_hidden_when_desktop_has_no_battery() {
    let mut with_bat = sample_state(SemanticTokens::dark_default(), false);
    with_bat.battery.is_present = true;
    let m_with = render_lock_rt("test-bat-on", with_bat).instances().len();

    let mut without_bat = sample_state(SemanticTokens::dark_default(), false);
    without_bat.battery.is_present = false;
    let m_without = render_lock_rt("test-bat-off", without_bat)
        .instances()
        .len();
    assert!(m_without < m_with);
}

#[test]
fn power_pill_inline_confirm_label_changes_when_armed() {
    assert_eq!(
        (
            LockPowerAction::Reboot.label(),
            LockPowerAction::Reboot.confirm_label(),
            LockPowerAction::Shutdown.label(),
            LockPowerAction::Shutdown.confirm_label(),
        ),
        (
            "Reboot",
            "Click again to reboot",
            "Shutdown",
            "Click again to shut down",
        )
    );
    assert_eq!(
        (truncate_label("Short", 40), truncate_label("0123456789", 5)),
        ("Short".to_owned(), "0123…".to_owned())
    );
    assert_eq!(
        (
            split_error_message("Authentication failed. Check your keyboard layout and try again."),
            split_error_message("Wrong password"),
        ),
        (
            (
                "Authentication failed.",
                Some("Check your keyboard layout and try again.")
            ),
            ("Wrong password", Some(DEFAULT_ERROR_HINT)),
        )
    );
}

#[test]
fn wallpaper_and_avatar_preserve_opaque_gradient_and_initials_bases() {
    for slug in ["kylver-dark", "kylver-light"] {
        let tokens = preset_by_name(slug).expect("preset");
        let pal = LockScreenPalette::from_look(&KylverLook::from_tokens(&tokens));
        let scrim_bg = composite_srgb_over(pal.wallpaper_scrim, pal.gradient_top);
        assert_min_contrast(
            slug,
            &[
                (
                    "hero_clock_scrim",
                    pal.hero_clock_ink,
                    scrim_bg,
                    MIN_LOCK_TEXT_CONTRAST_RATIO,
                ),
                (
                    "hero_date_scrim",
                    pal.hero_date_ink,
                    scrim_bg,
                    MIN_LOCK_TEXT_CONTRAST_RATIO,
                ),
            ],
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

        let rt = render_lock_rt("test-opaque-bases", state);
        let present = [
            "lock-backdrop",
            "lock-wallpaper-image",
            "lock-wallpaper-scrim",
            "lock-user-avatar-initials",
            "lock-user-avatar-image",
        ]
        .into_iter()
        .all(|key| rt.runtime().find(key).is_some());
        assert!(
            present,
            "{slug}: expected backdrop, scrim, and avatar layers"
        );
    }
}

#[test]
fn max_32_password_dots_fit_inside_field_without_colliding_with_submit_button() {
    let required_dots_width = (MAX_DISPLAYED_PASSWORD_DOTS as f32) * PASSWORD_DOT_SIZE_PX
        + (MAX_DISPLAYED_PASSWORD_DOTS as f32) * PASSWORD_DOT_GAP_PX
        + PASSWORD_CARET_WIDTH_PX;
    assert!(
        required_dots_width <= 294.0,
        "32 dots + caret ({required_dots_width:.1} px) exceed 294 px field content width"
    );

    let mut state = sample_state(SemanticTokens::dark_default(), true);
    state.password_dot_count = MAX_DISPLAYED_PASSWORD_DOTS;
    let rt = render_lock_rt("test-32-dots", state);
    let (caret_x, _) = rt.runtime().find("lock-password-caret").expect("caret");
    let (submit_x, _) = rt.runtime().find("lock-submit-button").expect("submit");
    assert!(
        caret_x + PASSWORD_CARET_WIDTH_PX * 0.5 < submit_x - 16.0,
        "caret center ({caret_x:.1}) collided with submit button (center {submit_x:.1})"
    );
}

#[test]
fn pointer_clicks_dispatch_submit_power_tap_and_backdrop_dismiss() {
    let mut state = sample_state(SemanticTokens::dark_default(), true);
    state.password_dot_count = 4;
    let mut rt = render_lock_rt("test-clicks", state);

    assert_eq!(
        click_control(&mut rt, "lock-submit-button"),
        vec![LockUiAction::SubmitPassword]
    );
    assert_eq!(
        click_control(&mut rt, "lock-power-reboot"),
        vec![LockUiAction::PowerTap(LockPowerAction::Reboot)]
    );

    rt.update_state(|s, _| {
        s.pending_power_confirm = Some(LockPowerAction::Reboot);
        true
    });
    let _ = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step armed");
    assert_eq!(
        click_control(&mut rt, "lock-power-reboot"),
        vec![LockUiAction::PowerTap(LockPowerAction::Reboot)]
    );
    assert_eq!(
        click_at(&mut rt, 40.0, 40.0),
        vec![LockUiAction::DismissPowerConfirm]
    );
}

#[test]
fn lock_screen_glyphs_rasterize_into_cpu_r8_atlas_for_primary_and_secondary_outputs() {
    let font_setup = lock_screen_font_setup();

    for is_primary in [true, false] {
        let mut state = sample_state(SemanticTokens::dark_default(), is_primary);
        state.caps_lock = true;
        state.error_message = Some("Authentication failed".to_owned());
        state.failed_attempts = 2;
        state.pending_power_confirm = Some(LockPowerAction::Shutdown);

        let name = if is_primary {
            "test-lock-glyphs-primary"
        } else {
            "test-lock-glyphs-secondary"
        };
        let mut rt = CpuPanelRuntime::new(name, state, lock_screen_view, (1280.0, 720.0), 1.0)
            .expect("create lock runtime");
        font_setup(rt.runtime_mut(), &SemanticTokens::dark_default());
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

        let meta = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step initial")
            .expect("initial committed");
        assert!(meta.atlas_dirty_y_end > meta.atlas_dirty_y_start);
        assert!(rt.has_frame_in_flight());

        let glyphs: Vec<_> = rt
            .instances()
            .iter()
            .filter(|inst| inst.kind() == Some(Kind::Glyph))
            .collect();
        assert!(glyphs.len() >= if is_primary { 40 } else { 10 });
        assert_uploaded_glyphs(&rt, &meta, &glyphs);
    }
}

fn assert_uploaded_glyphs(
    rt: &CpuPanelRuntime<LockSurfaceState>,
    meta: &FrameCommitMeta,
    glyph_instances: &[&Instance],
) {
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
    assert!(atlas_band.iter().filter(|&&b| b > 0).count() > 500);

    for glyph in glyph_instances {
        let uv_y = glyph.uv[1].max(0.0) as u32;
        let span_h = if glyph.uv[3] > 0.0 {
            glyph.uv[3]
        } else {
            glyph.rect[3]
        }
        .ceil() as u32;
        let in_band = uv_y >= meta.atlas_dirty_y_start
            && uv_y.saturating_add(span_h) <= meta.atlas_dirty_y_end.min(ATLAS_SIZE);
        assert!(glyph.radii[3] == 0.0 && glyph.params[2] == 0.0 && in_band);
    }
}

#[test]
fn lock_screen_4k_and_ultrawide_blurred_wallpaper_keeps_rune_ring_compact() {
    let tmp = TempDir::new().expect("tempdir");
    let wall_path = tmp.path().join("still-4k.png");
    let img = ImageBuffer::from_fn(320, 180, |x, y| {
        Rgba([((x * 255) / 320) as u8, ((y * 255) / 180) as u8, 180, 255])
    });
    img.save(&wall_path).expect("save wallpaper png");

    let mut backdrop = WallpaperBackdrop::from_path(Some(wall_path));
    assert!(backdrop.is_loaded());

    for (out_w, out_h) in [(3840_u32, 2160_u32), (5120_u32, 1440_u32)] {
        let prepared = backdrop.get_or_prepare(out_w, out_h).expect("prepared");
        assert!(
            prepared.width <= MAX_BLURRED_WALLPAPER_WIDTH
                && prepared.height <= MAX_BLURRED_WALLPAPER_HEIGHT
                && prepared.rgba.len() < 1024 * 1024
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
            .expect("step 4K")
            .expect("frame meta");
        assert_compact_wallpaper_ring(&rt, meta.slot_idx as usize);
    }
}

fn assert_compact_wallpaper_ring(rt: &CpuPanelRuntime<LockSurfaceState>, slot_idx: usize) {
    assert!(rt.ring_layout().image_region_bytes() <= 4 * 1024 * 1024);
    assert!((rt.ring_byte_size() as usize) <= 24 * 1024 * 1024);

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
            .any(|u| u.active && !u.rgba.is_empty() && u.rgba.len() <= 4 * 1024 * 1024)
    );
}

fn render_lock_rt(name: &str, state: LockSurfaceState) -> CpuPanelRuntime<LockSurfaceState> {
    render_lock_at(name, state, (1280.0, 720.0))
}

fn render_lock_at(
    name: &str,
    state: LockSurfaceState,
    size: (f32, f32),
) -> CpuPanelRuntime<LockSurfaceState> {
    let mut rt =
        CpuPanelRuntime::new(name, state, lock_screen_view, size, 1.0).expect("create runtime");
    let _ = rt.step_frame(0.0, PanelGlassSpec::default()).expect("step");
    rt
}

fn click_at(rt: &mut CpuPanelRuntime<LockSurfaceState>, x: f32, y: f32) -> Vec<LockUiAction> {
    rt.pointer_move(x, y);
    rt.pointer_button(x, y, PointerButton::Primary, true);
    rt.pointer_button(x, y, PointerButton::Primary, false);
    let _ = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step");
    rt.inspect_state(LockSurfaceState::drain_actions)
}

fn click_control(rt: &mut CpuPanelRuntime<LockSurfaceState>, key: &str) -> Vec<LockUiAction> {
    let (x, y) = rt.runtime().find(key).expect("button laid out");
    click_at(rt, x, y)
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
        .expect("step");
}

#[test]
fn media_controls_visibility_and_switch_disabled() {
    let active_rt = render_lock_rt(
        "test-media-on",
        sample_state(SemanticTokens::dark_default(), true),
    );
    assert!(
        [
            "lock-media-pill",
            "lock-media-prev",
            "lock-media-play-pause",
            "lock-media-next",
        ]
        .into_iter()
        .all(|key| active_rt.runtime().find(key).is_some())
    );

    let mut no_player_state = sample_state(SemanticTokens::dark_default(), true);
    no_player_state.media = None;
    let no_player_rt = render_lock_rt("test-media-no-player", no_player_state);
    assert!(no_player_rt.runtime().find("lock-media-pill").is_none());

    let disabled_cfg = LockRuntimeConfig {
        lock_config: LockConfig {
            show_media_widget: false,
            ..LockConfig::default()
        },
        media: Some(sample_media()),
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
        [
            click_control(&mut rt, "lock-media-prev"),
            click_control(&mut rt, "lock-media-play-pause"),
            click_control(&mut rt, "lock-media-next"),
        ],
        [
            vec![LockUiAction::MediaCommand(LockMediaCommand::Previous)],
            vec![LockUiAction::MediaCommand(LockMediaCommand::PlayPause)],
            vec![LockUiAction::MediaCommand(LockMediaCommand::Next)],
        ]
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
        assert!(click_control(&mut rt, key).is_empty());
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

fn render_lock_rgba(rt: &CpuPanelRuntime<LockSurfaceState>, bg: Color) -> image::RgbaImage {
    let r = rt.runtime();
    let (w, h) = (r.state.width, r.state.height);
    let scene = rune::render::cpu_boot::Scene::new(
        &r.instances,
        &r.text.atlas,
        &r.images,
        (w, h),
        [bg.r, bg.g, bg.b, 1.0],
    )
    .fade_stops(r.fade_stops())
    .srgb_blend(r.srgb_blend())
    .font_smoothing(r.font_smoothing())
    .degraded(true);
    let mut bgra = vec![0u8; w as usize * h as usize * 4];
    let mut target = rune::render::cpu_boot::Target::new(&mut bgra, w, h);
    let _ = rune::render::cpu_boot::paint(&scene, &mut target, 1).expect("cpu_boot paint");
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    image::RgbaImage::from_raw(w, h, bgra).expect("rgba image")
}

fn pixel_luminance(rgb: [u8; 3]) -> f32 {
    let [r, g, b] = rgb.map(|v| srgb_to_linear(v as f32 / 255.0));
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn rect_fg_bg_contrast(img: &image::RgbaImage, rect: [f32; 4]) -> f32 {
    let x0 = rect[0].floor().max(0.0) as u32;
    let y0 = rect[1].floor().max(0.0) as u32;
    let x1 = (rect[0] + rect[2]).ceil().min(img.width() as f32) as u32;
    let y1 = (rect[1] + rect[3]).ceil().min(img.height() as f32) as u32;
    let mut freq = std::collections::HashMap::<[u8; 3], usize>::new();
    let (mut min_l, mut max_l) = (f32::INFINITY, f32::NEG_INFINITY);
    for y in y0..y1 {
        for x in x0..x1 {
            let p = img.get_pixel(x, y);
            let rgb = [p[0], p[1], p[2]];
            *freq.entry(rgb).or_default() += 1;
            let l = pixel_luminance(rgb);
            min_l = min_l.min(l);
            max_l = max_l.max(l);
        }
    }
    let bg_rgb = freq
        .into_iter()
        .max_by_key(|&(_, count)| count)
        .expect("non-empty banner rect")
        .0;
    let bg_l = pixel_luminance(bg_rgb);
    let contrast = |a: f32, b: f32| (a.max(b) + 0.05) / (a.min(b) + 0.05);
    contrast(bg_l, min_l).max(contrast(bg_l, max_l))
}

#[test]
fn kylver_light_rendered_error_title_clears_aa_contrast() {
    let tokens = preset_by_name("kylver-light").expect("kylver-light preset");
    let look = KylverLook::from_tokens(&tokens);
    let pal = LockScreenPalette::from_look(&look);
    let mut state = clean_lock_state(tokens.clone(), true);
    state.width = 480;
    state.height = 640;
    state.caps_lock = true;
    state.error_message =
        Some("Authentication failed. Check your keyboard layout and try again.".to_owned());

    let mut rt = CpuPanelRuntime::new(
        "test-light-error-aa",
        state,
        lock_screen_view,
        (480.0, 640.0),
        1.0,
    )
    .expect("create runtime");
    lock_screen_font_setup()(rt.runtime_mut(), &tokens);
    let _ = rt.step_frame(0.0, PanelGlassSpec::default()).expect("step");

    let banner = element_rect(&rt, "lock-error-banner");
    let title_band = [banner[0] + 40.0, banner[1] + 6.0, banner[2] - 52.0, 22.0];
    let img = render_lock_rgba(&rt, pal.gradient_top);
    let ratio = rect_fg_bg_contrast(&img, title_band);
    assert!(
        ratio >= MIN_LOCK_TEXT_CONTRAST_RATIO,
        "kylver-light rendered error title contrast {ratio:.3}:1 < 4.5:1"
    );
}

#[test]
fn xkb_badge_and_error_banner_are_borderless_and_caret_uses_field_ink() {
    for (roundness, expect_zero) in [(0.0_f32, true), (1.0_f32, false)] {
        let mut tokens = SemanticTokens::dark_default();
        tokens.roundness = roundness;
        let pal = LockScreenPalette::from_look(&KylverLook::from_tokens(&tokens));
        let mut state = clean_lock_state(tokens, true);
        state.error_message =
            Some("Authentication failed. Check your keyboard layout and try again.".to_owned());
        let rt = render_lock_rt(&format!("test-borderless-{roundness}"), state);
        for key in ["lock-xkb-badge", "lock-error-banner"] {
            let inst = find_painted_instance(&rt, element_rect(&rt, key));
            assert!(
                inst.border[3] == 0.0,
                "`{key}` should be borderless, got border {:?}",
                inst.border
            );
        }
        let caret = find_painted_instance(&rt, element_rect(&rt, "lock-password-caret"));
        assert_eq!(caret.radii == [0.0; 4], expect_zero);
        let expected = [
            linear_to_srgb(pal.field_ink.r),
            linear_to_srgb(pal.field_ink.g),
            linear_to_srgb(pal.field_ink.b),
        ];
        let diff = (caret.fill[0] - expected[0]).abs()
            + (caret.fill[1] - expected[1]).abs()
            + (caret.fill[2] - expected[2]).abs();
        assert!(
            diff < 0.01,
            "caret fill {:?} != expected sRGB {:?}",
            caret.fill,
            expected
        );
    }
}
