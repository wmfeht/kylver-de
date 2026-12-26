// SPDX-License-Identifier: MIT

use kylver_tokens::SemanticTokens;

use super::typography::sanitize_tooltip_font_family;
use super::{
    LogicalRect, TOOLTIP_BORDER_WIDTH, TOOLTIP_OFFSET_PX, TooltipCommand, TooltipManager,
    TooltipRequest, TooltipStyle, clamp_tooltip_font_scale, compute_request_tooltip_rect,
    estimate_tooltip_size_with_style,
};

#[derive(Clone, Debug, PartialEq)]
pub struct TooltipSnapshot {
    pub owner_id: String,
    pub text: String,
    pub rect: LogicalRect,
    pub border_width: f32,
    pub corner_radius: f32,
    pub font_scale: f32,
    pub font_family: Option<String>,
    pub monitor_global_id: Option<u32>,
}

fn measure_rect(req: &TooltipRequest, style: &TooltipStyle) -> LogicalRect {
    let size = estimate_tooltip_size_with_style(&req.text, style);
    compute_request_tooltip_rect(req, size, TOOLTIP_OFFSET_PX)
}

impl TooltipManager {
    pub fn set_style(&self, border_width: f32, corner_radius: f32) {
        let safe_border = if border_width.is_finite() {
            border_width.max(0.0)
        } else {
            TOOLTIP_BORDER_WIDTH
        };
        let safe_radius = if corner_radius.is_finite() {
            corner_radius.max(0.0)
        } else {
            0.0
        };
        let changed = {
            let mut guard = self
                .style
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let border_changed = (guard.border_width - safe_border).abs() > 1e-4;
            guard.border_width = safe_border;
            guard.corner_radius = safe_radius;
            border_changed
        };
        if changed {
            self.recompute_visible_geometry();
        }
    }

    pub fn set_typography(&self, font_scale: f32, font_family: Option<&str>) {
        let safe_scale = clamp_tooltip_font_scale(font_scale);
        let safe_family = sanitize_tooltip_font_family(font_family);
        let changed = {
            let mut guard = self
                .style
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed =
                (guard.font_scale - safe_scale).abs() > 1e-4 || guard.font_family != safe_family;
            guard.font_scale = safe_scale;
            guard.font_family = safe_family;
            changed
        };
        if changed {
            self.recompute_visible_geometry();
        }
    }

    pub fn set_style_from_tokens(&self, tokens: &SemanticTokens) {
        let next = TooltipStyle::from_tokens(tokens);
        let sizing_changed = {
            let mut guard = self
                .style
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let sizing_changed = (guard.border_width - next.border_width).abs() > 1e-4
                || (guard.font_scale - next.font_scale).abs() > 1e-4
                || guard.font_family != next.font_family;
            *guard = next;
            sizing_changed
        };
        if sizing_changed {
            self.recompute_visible_geometry();
        }
    }

    #[must_use]
    pub fn style(&self) -> (f32, f32) {
        let guard = self
            .style
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.border_width, guard.corner_radius)
    }

    #[must_use]
    pub fn tooltip_style(&self) -> TooltipStyle {
        self.style
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    #[must_use]
    pub fn active_rect(&self) -> Option<LogicalRect> {
        *self
            .last_geometry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[must_use]
    pub fn active_snapshot(&self) -> Option<TooltipSnapshot> {
        let req = self.visible_request()?;
        let style = self.tooltip_style();
        let rect = self
            .active_rect()
            .unwrap_or_else(|| measure_rect(&req, &style));
        Some(TooltipSnapshot {
            owner_id: req.owner_id,
            text: req.text,
            rect,
            border_width: style.border_width,
            corner_radius: style.corner_radius,
            font_scale: style.font_scale,
            font_family: style.font_family,
            monitor_global_id: req.monitor_global_id,
        })
    }

    fn recompute_visible_geometry(&self) {
        let Some(req) = self.visible_request() else {
            return;
        };
        self.update_geometry(Some(&req));
    }

    fn update_geometry(&self, request: Option<&TooltipRequest>) {
        let rect = request.map(|req| measure_rect(req, &self.tooltip_style()));
        *self
            .last_geometry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = rect;
    }

    pub(super) fn apply_geometry(&self, cmd: &TooltipCommand) {
        match cmd {
            TooltipCommand::Show(req) => self.update_geometry(Some(req)),
            TooltipCommand::Hide => self.update_geometry(None),
            TooltipCommand::Noop | TooltipCommand::ScheduleTick(_) => {}
        }
    }
}
