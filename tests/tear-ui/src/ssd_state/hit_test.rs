// SPDX-License-Identifier: MIT

use super::{SsdAction, SsdApp};
use kylver_core::{Anchor, DecorationStyle, Rect, WindowId, WindowPose};
use kylver_ssd::{
    SsdHitZone, SsdMetrics, SsdNegotiationMode, SsdTabItem, SsdWindowSpec, SsdWindowState,
    compute_tab_strip_layout, compute_titlebar_layout, hit_test_window, hit_test_window_local,
    inverse_transform_point, negotiate_decoration_style,
};
use std::f32::consts::FRAC_PI_2;

fn forward_transform(pose: &WindowPose, lx: f32, ly: f32) -> (f32, f32) {
    let ax = pose.rect.width * pose.anchor.x;
    let ay = pose.rect.height * pose.anchor.y;
    let ox = pose.rect.x + ax;
    let oy = pose.rect.y + ay;
    let sx = (lx - ax) * pose.scale;
    let sy = (ly - ay) * pose.scale;
    let (sin_r, cos_r) = pose.rotation.sin_cos();
    let rx = sx * cos_r - sy * sin_r;
    let ry = sx * sin_r + sy * cos_r;
    (ox + rx, oy + ry)
}

fn window_tabs(tab_count: usize) -> Vec<SsdTabItem> {
    (0..tab_count)
        .map(|i| SsdTabItem {
            window_id: WindowId(200 + i as u64),
            title: format!("Tab {i}"),
            app_id: "foot".to_owned(),
            active: i == 0,
            focused: i == 0,
        })
        .collect()
}

fn decoration_style(style: u8) -> DecorationStyle {
    match style % 4 {
        0 => DecorationStyle::None,
        1 => DecorationStyle::TilingBorder,
        2 => DecorationStyle::TabStrip,
        _ => DecorationStyle::FloatingTitlebar,
    }
}

fn window_state(state: u8) -> SsdWindowState {
    match state % 4 {
        0 => SsdWindowState::Normal,
        1 => SsdWindowState::Focused,
        2 => SsdWindowState::Grabbed,
        _ => SsdWindowState::DropTarget,
    }
}

fn hit_test_pose(
    dec_style: DecorationStyle,
    (w, h): (f32, f32),
    scale: f32,
    rotation_idx: u8,
) -> WindowPose {
    let rotation = match rotation_idx % 4 {
        0 => 0.0,
        1 => 0.3,
        2 => -0.3,
        _ => FRAC_PI_2,
    };
    WindowPose {
        rect: Rect::new(100.0, 80.0, w, h),
        scale,
        anchor: Anchor { x: 0.5, y: 0.5 },
        rotation,
        opacity: 1.0,
        decorations: dec_style,
        ..WindowPose::default()
    }
}

impl SsdApp {
    pub(super) fn check_hit_test(&mut self, action: SsdAction) {
        let SsdAction::CheckHitTest {
            style,
            state,
            floating,
            maximized,
            w,
            h,
            scale,
            rotation_idx,
            tab_count,
        } = action
        else {
            unreachable!("expected hit test")
        };
        let dec_style = decoration_style(style);
        self.check_fullscreen(dec_style);
        let win_state = window_state(state);
        let pose = hit_test_pose(dec_style, (w, h), scale, rotation_idx);
        let tabs = window_tabs(tab_count);
        let spec = SsdWindowSpec {
            window_id: WindowId(50),
            title: "Test Window".to_owned(),
            app_id: "foot".to_owned(),
            style: dec_style,
            state: win_state,
            is_floating: floating,
            is_maximized: maximized,
            pose: pose.clone(),
            tabs,
            hovered_zone: None,
        };
        let metrics = SsdMetrics::from_tokens(&self.tokens);

        self.check_roundtrip(&pose);
        self.check_titlebar(&spec, &metrics, &pose);
        if dec_style == DecorationStyle::TabStrip {
            self.check_slots(&spec, &metrics);
        }
    }

    fn check_fullscreen(&mut self, dec_style: DecorationStyle) {
        // Fullscreen negotiation invariant.
        for mode in [
            SsdNegotiationMode::PreferSsd,
            SsdNegotiationMode::ForceSsd,
            SsdNegotiationMode::AllowCsd,
        ] {
            if negotiate_decoration_style(mode, dec_style, true, true) != DecorationStyle::None {
                self.invariant_err = Some((
                    "fullscreen-disables-ssd".to_owned(),
                    format!("fullscreen with {mode:?} did not return None"),
                ));
            }
        }
    }

    fn check_roundtrip(&mut self, pose: &WindowPose) {
        let (w, h) = (pose.rect.width, pose.rect.height);
        let has_interior = w > 4.0 && h > 4.0;
        if has_interior && pose.scale > 0.01 {
            let (wx, wy) = forward_transform(pose, w * 0.5, h * 0.5);
            if let Some((rx, ry)) = inverse_transform_point(pose, wx, wy) {
                if (rx - w * 0.5).abs() > 1e-2 || (ry - h * 0.5).abs() > 1e-2 {
                    self.invariant_err = Some((
                        "inverse-transform-roundtrip".to_owned(),
                        format!("roundtrip ({rx},{ry}) != ({},{})", w * 0.5, h * 0.5),
                    ));
                }
            } else {
                self.invariant_err = Some((
                    "inverse-transform-center-some".to_owned(),
                    format!("center failed inverse_transform for pose {pose:?}"),
                ));
            }
        }
    }

    fn check_titlebar(&mut self, spec: &SsdWindowSpec, metrics: &SsdMetrics, pose: &WindowPose) {
        let (w, h) = (pose.rect.width, pose.rect.height);
        let (dec_style, win_state) = (spec.style, spec.state);
        let (floating, maximized) = (spec.is_floating, spec.is_maximized);
        // Titlebar button hit-test accuracy when FloatingTitlebar & tall enough for titlebar.
        let insets = metrics.insets(dec_style, win_state);
        let fits = dec_style == DecorationStyle::FloatingTitlebar
            && w >= 40.0
            && h >= insets.top + insets.bottom + 20.0;
        if !fits {
            return;
        }
        let layout = compute_titlebar_layout(w, win_state, metrics);
        for (btn_opt, expected) in [
            (layout.close_button, SsdHitZone::ButtonClose),
            (layout.maximize_button, SsdHitZone::ButtonMaximize),
            (layout.float_button, SsdHitZone::ButtonFloat),
        ] {
            if let Some(btn) = btn_opt {
                let cx = btn.x + btn.width * 0.5;
                let cy = btn.y + btn.height * 0.5;
                let local_hit = hit_test_window_local(spec, metrics, cx, cy);
                if local_hit != Some(expected) {
                    self.invariant_err = Some((
                        "titlebar-button-center-hits-button".to_owned(),
                        format!(
                            "w={w} h={h} state={win_state:?} floating={floating} max={maximized} btn={btn:?} center=({cx},{cy}) hit={local_hit:?} != Some({expected:?})"
                        ),
                    ));
                    break;
                }
                let (wx, wy) = forward_transform(pose, cx, cy);
                let _ = hit_test_window(spec, &self.tokens, wx, wy);
            }
        }
    }

    fn check_slots(&mut self, spec: &SsdWindowSpec, metrics: &SsdMetrics) {
        let w = spec.pose.rect.width;
        let win_state = spec.state;
        let tab_count = spec.tabs.len();
        let slots = compute_tab_strip_layout(w, win_state, tab_count, metrics);
        if slots.len() != tab_count {
            self.invariant_err = Some((
                "tab-strip-slot-count".to_owned(),
                format!("expected {tab_count} slots, got {}", slots.len()),
            ));
        }
        for pair in slots.windows(2) {
            if pair[0].rect.x + pair[0].rect.width > pair[1].rect.x + 1e-3 {
                self.invariant_err = Some((
                    "tab-strip-slots-disjoint".to_owned(),
                    format!("overlapping tab slots: {:?} and {:?}", pair[0], pair[1]),
                ));
            }
        }
    }
}
