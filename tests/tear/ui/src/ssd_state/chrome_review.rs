// SPDX-License-Identifier: MIT

use kylver_core::{
    ButtonSide, ChromeMode, ChromeSpec, ColorRef, MAX_COMPACT_INDICATOR_PX,
    MIN_COMPACT_INDICATOR_PX, Rect, TabStyle, TitlebarAlign, TitlebarButton, WindowId, WindowPose,
};
use kylver_kit::KylverLook;
use kylver_ssd::{
    ResizeEdge, SsdHitGeometry, SsdHitZone, SsdMetrics, SsdSyncOptions, SsdTabItem, SsdWindowSpec,
    SsdWindowState, TabStripHitState, compute_tab_strip_layout, compute_titlebar_layout,
    hit_test_window_geometry_local, hit_test_window_local, is_local_point_in_client_area,
};
use kylver_tokens::Rgba;
use rune::Color;
use rune::render::KIND_RECT;

use super::SsdApp;

fn color_eq(a: [f32; 4], b: [f32; 4]) -> bool {
    (a[0] - b[0]).abs() < 2e-3
        && (a[1] - b[1]).abs() < 2e-3
        && (a[2] - b[2]).abs() < 2e-3
        && (a[3] - b[3]).abs() < 2e-3
}

fn tab_style_from_u8(style: u8) -> TabStyle {
    match style % 4 {
        0 => TabStyle::Underline,
        1 => TabStyle::Folders,
        2 => TabStyle::Compact,
        _ => TabStyle::Pills,
    }
}

fn base_spec(mode: ChromeMode, chrome: ChromeSpec, (w, h): (f32, f32)) -> SsdWindowSpec {
    SsdWindowSpec {
        window_id: WindowId(77),
        title: "Review".to_owned(),
        app_id: "foot".to_owned(),
        chrome_mode: mode,
        chrome,
        state: SsdWindowState::Focused,
        is_floating: true,
        is_maximized: false,
        pose: WindowPose {
            rect: Rect::new(0.0, 0.0, w, h),
            ..WindowPose::default()
        },
        tabs: Vec::new(),
        hovered_zone: None,
    }
}

impl SsdApp {
    pub(super) fn check_narrow_buttons(
        &mut self,
        left_side: bool,
        width: f32,
        include_close: bool,
        close_outermost: bool,
        with_icon: bool,
    ) {
        let mut chrome = ChromeSpec::default();
        chrome.titlebar.button_side = if left_side {
            ButtonSide::Left
        } else {
            ButtonSide::Right
        };
        chrome.titlebar.button_size = Some(24.0);
        chrome.titlebar.button_gap = Some(4.0);
        chrome.titlebar.padding_x = Some(4.0);
        chrome.titlebar.buttons =
            button_order(left_side, include_close, close_outermost, with_icon);

        let metrics = SsdMetrics::from_tokens_and_chrome(&self.tokens, &chrome).without_border();
        let layout = compute_titlebar_layout(width, SsdWindowState::Focused, &metrics);
        if layout.buttons.len() == 1
            && include_close
            && layout.buttons[0].kind != TitlebarButton::Close
        {
            self.invariant_err = Some((
                "narrow-single-button-prefers-close".to_owned(),
                format!(
                    "left={left_side} width={width} order={:?} kept {:?}",
                    chrome.titlebar.buttons, layout.buttons[0].kind
                ),
            ));
            return;
        }
        if layout.buttons.len() == 1 && !include_close {
            let expected = if left_side {
                chrome.titlebar.buttons[0]
            } else {
                *chrome.titlebar.buttons.last().expect("non-empty order")
            };
            if layout.buttons[0].kind != expected {
                self.invariant_err = Some((
                    "narrow-single-button-no-close".to_owned(),
                    format!("expected {expected:?}, got {:?}", layout.buttons[0].kind),
                ));
                return;
            }
        }
        for pair in layout.buttons.windows(2) {
            if pair[0].rect.x + pair[0].rect.width > pair[1].rect.x + 1e-3 {
                self.invariant_err = Some((
                    "titlebar-buttons-disjoint".to_owned(),
                    format!("overlapping slots {:?} and {:?}", pair[0], pair[1]),
                ));
                return;
            }
        }
        if let Some(slot) = layout
            .buttons
            .iter()
            .find(|s| s.kind == TitlebarButton::Close)
        {
            let spec = base_spec(ChromeMode::Titlebar, chrome, (width.max(40.0), 120.0));
            let cx = slot.rect.x + slot.rect.width * 0.5;
            let cy = slot.rect.y + slot.rect.height * 0.5;
            if width >= 40.0
                && hit_test_window_local(&spec, &metrics, cx, cy) != Some(SsdHitZone::ButtonClose)
            {
                self.invariant_err = Some((
                    "narrow-close-slot-hittable".to_owned(),
                    format!(
                        "width={width} left={left_side} close slot {slot:?} missed ButtonClose"
                    ),
                ));
            }
        }
    }

    pub(super) fn check_left_empty_titlebar(
        &mut self,
        padding_x: f32,
        draw_border: bool,
        aligned_center: bool,
        collapsed_buttons: bool,
    ) {
        let mut chrome = ChromeSpec::default();
        chrome.titlebar.button_side = ButtonSide::Left;
        chrome.titlebar.padding_x = Some(padding_x);
        chrome.titlebar.title_align = if aligned_center {
            TitlebarAlign::Center
        } else {
            TitlebarAlign::Left
        };
        chrome.titlebar.show_focus_dot = true;
        chrome.titlebar.show_icon = false;
        chrome.titlebar.show_title = true;
        chrome.titlebar.buttons = if collapsed_buttons {
            vec![TitlebarButton::Close]
        } else {
            Vec::new()
        };
        let width = if collapsed_buttons { 0.5 } else { 420.0 };
        let height = 220.0;
        let base_metrics = SsdMetrics::from_tokens_and_chrome(&self.tokens, &chrome);
        let metrics = if draw_border {
            base_metrics
        } else {
            base_metrics.without_border()
        };
        let bw = metrics.border_width(SsdWindowState::Focused);
        let layout = compute_titlebar_layout(width, SsdWindowState::Focused, &metrics);
        if !layout.buttons.is_empty() {
            self.invariant_err = Some((
                "left-empty-buttons-expected-empty".to_owned(),
                format!(
                    "expected empty buttons for width={width}, got {:?}",
                    layout.buttons
                ),
            ));
            return;
        }
        let spec = base_spec(ChromeMode::Titlebar, chrome, (width, height));
        let options = SsdSyncOptions {
            theme_revision: self.theme_rev,
            draw_border,
        };
        let (instances, _) = self
            .builder
            .sync_window_with_options(&spec, &self.tokens, options);
        if !collapsed_buttons && !aligned_center {
            let expected_x = bw + padding_x;
            if (layout.title_rect.x - expected_x).abs() > 1e-3 {
                self.invariant_err = Some((
                    "left-empty-title-rect-x".to_owned(),
                    format!(
                        "expected title_rect.x={expected_x}, got {}",
                        layout.title_rect.x
                    ),
                ));
                return;
            }
            let dot_x = instances
                .iter()
                .find(|inst| {
                    inst.params[1] == KIND_RECT
                        && (inst.rect[2] - 6.0).abs() < 0.25
                        && (inst.rect[3] - 6.0).abs() < 0.25
                })
                .map(|inst| inst.rect[0]);
            let Some(actual_dot_x) = dot_x else {
                self.invariant_err = Some((
                    "left-empty-focus-dot-missing".to_owned(),
                    format!("missing 6x6 focus dot for padding_x={padding_x} border={draw_border}"),
                ));
                return;
            };
            if (actual_dot_x - expected_x).abs() > 1.0 {
                self.invariant_err = Some((
                    "left-empty-focus-dot-x".to_owned(),
                    format!(
                        "padding_x={padding_x} border={draw_border}: focus dot x={actual_dot_x} != expected {expected_x}"
                    ),
                ));
            }
        }
    }

    pub(super) fn check_borderless_compact_buttons(
        &mut self,
        button_side_left: bool,
        padding_x: f32,
        include_icon: bool,
        floating: bool,
    ) {
        let mut chrome = ChromeSpec::default();
        chrome.titlebar.height = Some(30.0);
        chrome.titlebar.padding_x = Some(padding_x);
        chrome.titlebar.button_size = Some(24.0);
        chrome.titlebar.button_gap = Some(4.0);
        chrome.titlebar.button_side = if button_side_left {
            ButtonSide::Left
        } else {
            ButtonSide::Right
        };
        chrome.titlebar.buttons = match (button_side_left, include_icon) {
            (false, false) => vec![TitlebarButton::Maximize, TitlebarButton::Close],
            (false, true) => vec![
                TitlebarButton::Icon,
                TitlebarButton::Maximize,
                TitlebarButton::Close,
            ],
            (true, false) => vec![TitlebarButton::Close, TitlebarButton::Maximize],
            (true, true) => vec![
                TitlebarButton::Icon,
                TitlebarButton::Close,
                TitlebarButton::Maximize,
            ],
        };
        let metrics = SsdMetrics::from_tokens_and_chrome(&self.tokens, &chrome).without_border();
        let mut spec = base_spec(ChromeMode::Titlebar, chrome, (480.0, 320.0));
        spec.is_floating = floating;
        let layout = compute_titlebar_layout(480.0, SsdWindowState::Focused, &metrics);
        for slot in &layout.buttons {
            let cx = slot.rect.x + slot.rect.width * 0.5;
            if slot.kind == TitlebarButton::Icon {
                let hit = hit_test_window_local(&spec, &metrics, cx, 3.0);
                if floating && !matches!(hit, Some(SsdHitZone::BorderResize(_))) {
                    self.invariant_err = Some((
                        "borderless-icon-allows-resize".to_owned(),
                        format!("decorative Icon slot blocked top resize band: {hit:?}"),
                    ));
                    return;
                }
                continue;
            }
            if slot.rect.y >= 4.0 {
                self.invariant_err = Some((
                    "compact-button-overlaps-band".to_owned(),
                    format!("expected slot.rect.y < 4.0, got {:?}", slot.rect),
                ));
                return;
            }
            let expected = match slot.kind {
                TitlebarButton::Close => SsdHitZone::ButtonClose,
                TitlebarButton::Maximize => SsdHitZone::ButtonMaximize,
                TitlebarButton::Minimize => SsdHitZone::ButtonMinimize,
                TitlebarButton::Pin => SsdHitZone::ButtonFloat,
                TitlebarButton::Icon => unreachable!(),
            };
            for (px, py) in [
                (cx, 3.0),
                (cx, slot.rect.y + 0.1),
                (slot.rect.x + 0.5, 3.0),
                (slot.rect.x + slot.rect.width - 0.5, 3.0),
            ] {
                let hit = hit_test_window_local(&spec, &metrics, px, py);
                if hit != Some(expected) {
                    self.invariant_err = Some((
                        "borderless-button-beats-resize".to_owned(),
                        format!(
                            "floating={floating} left={button_side_left} pad={padding_x} ({px},{py}) hit={hit:?} != {expected:?}"
                        ),
                    ));
                    return;
                }
                if is_local_point_in_client_area(
                    &SsdHitGeometry::from_spec(&spec),
                    &metrics,
                    px,
                    py,
                ) {
                    self.invariant_err = Some((
                        "borderless-button-not-client-area".to_owned(),
                        format!("button pixel ({px},{py}) treated as client area"),
                    ));
                    return;
                }
            }
        }
        let drag_x = layout.title_rect.x + layout.title_rect.width * 0.5;
        let top_hit = hit_test_window_local(&spec, &metrics, drag_x, 2.0);
        if floating && top_hit != Some(SsdHitZone::BorderResize(ResizeEdge::Top)) {
            self.invariant_err = Some((
                "borderless-drag-keeps-top-resize".to_owned(),
                format!("expected BorderResize(Top) at ({drag_x}, 2.0), got {top_hit:?}"),
            ));
        } else if !floating && matches!(top_hit, Some(SsdHitZone::BorderResize(_))) {
            self.invariant_err = Some((
                "tiled-borderless-no-resize".to_owned(),
                format!("tiled borderless returned resize hit {top_hit:?}"),
            ));
        }
    }

    pub(super) fn check_active_chrome_spec(
        &mut self,
        titlebar_height: f32,
        tab_style: u8,
        compact_thickness: u32,
        indicator_height: f32,
    ) {
        let mut chrome = ChromeSpec::default();
        chrome.titlebar.height = Some(titlebar_height);
        let style = tab_style_from_u8(tab_style);
        chrome.tab_strip.style = style;
        chrome.tab_strip.compact_indicator_thickness = compact_thickness;
        chrome.tab_strip.indicator_height = indicator_height;
        let metrics = SsdMetrics::from_tokens_and_chrome(&self.tokens, &chrome).without_border();

        let clamped_tb = titlebar_height.clamp(24.0, 64.0);
        let spec = base_spec(ChromeMode::Titlebar, chrome, (500.0, 360.0));
        let geom = SsdHitGeometry::from_spec(&spec);
        let inside_bar_y = clamped_tb - 1.0;
        let below_bar_y = clamped_tb + 1.0;
        if is_local_point_in_client_area(&geom, &metrics, 250.0, inside_bar_y) {
            self.invariant_err = Some((
                "recipe-height-not-client-area".to_owned(),
                format!("y={inside_bar_y} inside height={clamped_tb} reported as client area"),
            ));
            return;
        }
        if hit_test_window_local(&spec, &metrics, 250.0, inside_bar_y)
            != Some(SsdHitZone::TitlebarDrag)
        {
            self.invariant_err = Some((
                "recipe-height-titlebar-drag".to_owned(),
                format!("y={inside_bar_y} did not hit TitlebarDrag"),
            ));
            return;
        }
        if !is_local_point_in_client_area(&geom, &metrics, 250.0, below_bar_y) {
            self.invariant_err = Some((
                "below-recipe-height-client-area".to_owned(),
                format!("y={below_bar_y} below height={clamped_tb} not in client area"),
            ));
            return;
        }

        let expected_ind = if style == TabStyle::Compact {
            (compact_thickness as f32).clamp(
                MIN_COMPACT_INDICATOR_PX as f32,
                MAX_COMPACT_INDICATOR_PX as f32,
            )
        } else {
            indicator_height.clamp(1.0, 6.0)
        };
        if (metrics.tab_indicator_height - expected_ind).abs() > 1e-3 {
            self.invariant_err = Some((
                "tab-indicator-height-style".to_owned(),
                format!(
                    "style={style:?} compact={compact_thickness} ind={indicator_height}: got {} != {expected_ind}",
                    metrics.tab_indicator_height
                ),
            ));
        }
    }

    pub(super) fn check_tab_active_background(
        &mut self,
        style_idx: u8,
        explicit_bg: bool,
        active_first: bool,
    ) {
        let style = tab_style_from_u8(style_idx);
        let explicit_color = Color::srgb_u8(0x11, 0x22, 0x33);
        let mut chrome = ChromeSpec::default();
        chrome.tab_strip.style = style;
        chrome.tab_strip.compact_indicator_thickness = 5;
        chrome.tab_strip.active_background =
            explicit_bg.then_some(ColorRef::rgba(Rgba::from_rgb8(0x11, 0x22, 0x33)));
        let mut spec = base_spec(ChromeMode::TabStrip, chrome.clone(), (480.0, 300.0));
        spec.tabs = vec![
            SsdTabItem {
                window_id: WindowId(1),
                title: "One".to_owned(),
                app_id: "foot".to_owned(),
                active: active_first,
                focused: active_first,
                urgent: false,
            },
            SsdTabItem {
                window_id: WindowId(2),
                title: "Two".to_owned(),
                app_id: "foot".to_owned(),
                active: !active_first,
                focused: !active_first,
                urgent: false,
            },
        ];
        let options = SsdSyncOptions {
            theme_revision: self.theme_rev,
            draw_border: false,
        };
        let (instances, _) = self
            .builder
            .sync_window_with_options(&spec, &self.tokens, options);
        let metrics = SsdMetrics::from_tokens_and_chrome(&self.tokens, &chrome).without_border();
        let active_idx = usize::from(!active_first);
        let slots = compute_tab_strip_layout(480.0, SsdWindowState::Focused, 2, &metrics);
        let slot = &slots[active_idx];
        let matches_active_rect = |inst: &&rune::render::Instance| {
            inst.params[1] == KIND_RECT
                && (inst.rect[0] - slot.rect.x).abs() < 1.0
                && (inst.rect[2] - slot.rect.width).abs() < 1.0
                && (inst.rect[3] - slot.rect.height).abs() < 1.0
        };
        let look = KylverLook::from_tokens(&self.tokens);
        if explicit_bg {
            let want = explicit_color.premul_srgb(1.0);
            if !instances
                .iter()
                .filter(matches_active_rect)
                .any(|inst| color_eq(inst.fill, want))
            {
                self.invariant_err = Some((
                    "tab-explicit-active-bg-missing".to_owned(),
                    format!("style={style:?} did not emit explicit active_background {want:?}"),
                ));
                return;
            }
        } else if style == TabStyle::Folders {
            let want = look.bg_elevated.premul_srgb(1.0);
            if !instances
                .iter()
                .filter(matches_active_rect)
                .any(|inst| color_eq(inst.fill, want))
            {
                self.invariant_err = Some((
                    "folders-default-active-bg".to_owned(),
                    format!("Folders active tab missing default bg_elevated {want:?}"),
                ));
                return;
            }
        } else if style == TabStyle::Underline {
            let elevated = look.bg_elevated.premul_srgb(1.0);
            if instances
                .iter()
                .filter(matches_active_rect)
                .any(|inst| inst.fill[3] > 0.01 && color_eq(inst.fill, elevated))
            {
                self.invariant_err = Some((
                    "underline-default-transparent".to_owned(),
                    "Underline active tab unexpectedly emitted bg_elevated".to_owned(),
                ));
                return;
            }
        }
        let indicator_hit = hit_test_window_geometry_local(
            &SsdHitGeometry::from_spec(&spec),
            TabStripHitState {
                tab_count: 2,
                active_index: Some(active_idx),
                hovered_tab: None,
            },
            &metrics,
            slot.rect.x + slot.rect.width * 0.5,
            slot.rect.y + slot.rect.height - 1.0,
        );
        if !matches!(indicator_hit, Some(SsdHitZone::TabSelect(idx)) if idx == active_idx) {
            self.invariant_err = Some((
                "tab-slot-hit-active".to_owned(),
                format!("expected TabSelect({active_idx}), got {indicator_hit:?}"),
            ));
            return;
        }
        if style == TabStyle::Compact {
            let want_h = metrics.tab_indicator_height;
            let has_ind = instances.iter().any(|inst| {
                inst.params[1] == KIND_RECT
                    && (inst.rect[0] - slot.rect.x).abs() < 1.0
                    && (inst.rect[2] - slot.rect.width).abs() < 1.0
                    && (inst.rect[3] - want_h).abs() < 0.75
            });
            if !has_ind {
                self.invariant_err = Some((
                    "compact-indicator-rendered-height".to_owned(),
                    format!("expected Compact indicator bar height {want_h}"),
                ));
            }
        }
    }
}

fn button_order(
    left_side: bool,
    include_close: bool,
    close_outermost: bool,
    with_icon: bool,
) -> Vec<TitlebarButton> {
    if !include_close {
        return vec![TitlebarButton::Minimize, TitlebarButton::Maximize];
    }
    if with_icon {
        return vec![TitlebarButton::Icon, TitlebarButton::Close];
    }
    match (left_side, close_outermost) {
        (true, true) | (false, false) => vec![
            TitlebarButton::Close,
            TitlebarButton::Minimize,
            TitlebarButton::Maximize,
        ],
        (true, false) | (false, true) => vec![
            TitlebarButton::Minimize,
            TitlebarButton::Maximize,
            TitlebarButton::Close,
        ],
    }
}
