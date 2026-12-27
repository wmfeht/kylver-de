// SPDX-License-Identifier: MIT

use crate::luau_renderer::RenderViewCtx;
use kylver_kit::panel_ui::panel_card_frame_with_effects;
use kylver_luau::{ModalChrome, ModalPlacement, ModalSpec};
use kylver_shell_core::{ActiveModal, ComponentHost, LogicalRect};
use rune::{El, col, el};

#[derive(Clone, Copy, Debug)]
pub(super) struct ModalConstraints {
    mon_width: f32,
    mon_height: f32,
    max_width: f32,
    max_height: f32,
    explicit_width: Option<f32>,
    explicit_height: Option<f32>,
}

pub(super) fn resolve_modal_constraints(
    spec: &ModalSpec,
    output_size: (f32, f32),
) -> ModalConstraints {
    let mon_width = if output_size.0.is_finite() {
        output_size.0.max(320.0)
    } else {
        1920.0
    };
    let mon_height = if output_size.1.is_finite() {
        output_size.1.max(240.0)
    } else {
        1080.0
    };
    let max_w_frac = if spec.max_width_fraction.is_finite() {
        spec.max_width_fraction.clamp(0.1, 1.0)
    } else {
        0.9
    };
    let max_h_frac = if spec.max_height_fraction.is_finite() {
        spec.max_height_fraction.clamp(0.1, 1.0)
    } else {
        0.9
    };
    let max_width = (mon_width * max_w_frac).max(240.0).min(mon_width);
    let max_height = (mon_height * max_h_frac).max(160.0).min(mon_height);
    let explicit_width = spec
        .width
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(240.0, max_width));
    let explicit_height = spec
        .height
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(160.0, max_height));

    ModalConstraints {
        mon_width,
        mon_height,
        max_width,
        max_height,
        explicit_width,
        explicit_height,
    }
}

#[must_use]
pub fn resolve_modal_rect(spec: &ModalSpec, output_size: (f32, f32)) -> LogicalRect {
    let c = resolve_modal_constraints(spec, output_size);
    match spec.placement {
        ModalPlacement::Fullscreen => LogicalRect {
            x: 0.0,
            y: 0.0,
            width: c.mon_width,
            height: c.mon_height,
        },
        ModalPlacement::Center => {
            let w = c.explicit_width.unwrap_or(c.max_width);
            let h = c.explicit_height.unwrap_or(c.max_height);
            LogicalRect {
                x: ((c.mon_width - w) * 0.5).max(0.0),
                y: ((c.mon_height - h) * 0.5).max(0.0),
                width: w,
                height: h,
            }
        }
        ModalPlacement::TopDock => {
            let w = c.explicit_width.unwrap_or(c.max_width);
            let h = c.explicit_height.unwrap_or(c.max_height);
            LogicalRect {
                x: ((c.mon_width - w) * 0.5).max(0.0),
                y: 44.0_f32.min((c.mon_height - h).max(0.0)),
                width: w,
                height: h,
            }
        }
        ModalPlacement::BottomDock => {
            let w = c.explicit_width.unwrap_or(c.max_width);
            let h = c.explicit_height.unwrap_or(c.max_height);
            LogicalRect {
                x: ((c.mon_width - w) * 0.5).max(0.0),
                y: (c.mon_height - h - 24.0).max(0.0),
                width: w,
                height: h,
            }
        }
    }
}

pub(super) fn dock_bounds(
    placement: ModalPlacement,
    constraints: ModalConstraints,
) -> (f32, ModalConstraints) {
    let dock_margin = match placement {
        ModalPlacement::TopDock => 44.0_f32
            .min((constraints.mon_height - constraints.explicit_height.unwrap_or(160.0)).max(0.0)),
        ModalPlacement::BottomDock => 24.0_f32
            .min((constraints.mon_height - constraints.explicit_height.unwrap_or(160.0)).max(0.0)),
        ModalPlacement::Center | ModalPlacement::Fullscreen => 0.0,
    };
    let effective_max_h = match placement {
        ModalPlacement::TopDock | ModalPlacement::BottomDock => constraints
            .max_height
            .min((constraints.mon_height - dock_margin).max(160.0)),
        ModalPlacement::Center | ModalPlacement::Fullscreen => constraints.max_height,
    };
    (
        dock_margin,
        ModalConstraints {
            max_height: effective_max_h,
            ..constraints
        },
    )
}

fn apply_card_padding(mut card: El, spec: &ModalSpec, ctx: &RenderViewCtx<'_>) -> El {
    let Some(pad) = spec.card_padding.filter(|p| p.is_finite() && *p >= 0.0) else {
        return card;
    };
    card = card.padding(pad).gap(0.0);
    if pad == 0.0 {
        let radius = ctx.look.panel_corner_radius(ctx.panel_style.corner_radius);
        card = card.clip_rounded(radius);
    }
    card
}

fn build_modal_card(modal: &ActiveModal, width: f32, ctx: &RenderViewCtx<'_>, body: El) -> El {
    let card = panel_card_frame_with_effects(
        &format!("luau-modal-card:{}", modal.ext_id),
        &modal.ext_id,
        width,
        ctx.panel_style.corner_radius,
        1.0,
        ctx.look,
        Some(&ctx.look.effects),
        [body],
    )
    .on_background_press(|_host: &mut ComponentHost| {});
    apply_card_padding(card, &modal.spec, ctx)
}

pub(super) fn frame_modal(
    modal: &ActiveModal,
    constraints: ModalConstraints,
    ctx: &RenderViewCtx<'_>,
    body: El,
) -> El {
    match (modal.spec.placement, modal.spec.chrome) {
        (ModalPlacement::Fullscreen, ModalChrome::Card) => {
            build_modal_card(modal, constraints.mon_width, ctx, body)
                .w_full()
                .h_full()
        }
        (ModalPlacement::Fullscreen, ModalChrome::Frameless) => col()
            .key(format!("luau-modal-frameless:{}", modal.ext_id))
            .w_full()
            .h_full()
            .on_background_press(|_host: &mut ComponentHost| {})
            .child(body),
        (_, ModalChrome::Card) => {
            let width = constraints.explicit_width.unwrap_or(constraints.max_width);
            let mut card = build_modal_card(modal, width, ctx, body)
                .max_w(constraints.max_width)
                .max_h(constraints.max_height);
            if constraints.explicit_width.is_none() {
                card = card.w_fit().min_w(240.0_f32.min(constraints.max_width));
            }
            if let Some(h) = constraints.explicit_height {
                card = card.h(h.min(constraints.max_height));
            }
            card
        }
        (_, ModalChrome::Frameless) => {
            let mut frame = col()
                .key(format!("luau-modal-frameless:{}", modal.ext_id))
                .max_w(constraints.max_width)
                .max_h(constraints.max_height)
                .on_background_press(|_host: &mut ComponentHost| {})
                .child(body);
            if let Some(w) = constraints.explicit_width {
                frame = frame.w(w);
            } else {
                frame = frame.w_fit().items_center();
            }
            if let Some(h) = constraints.explicit_height {
                frame = frame.h(h.min(constraints.max_height));
            }
            frame
        }
    }
}

pub(super) fn position_modal(
    modal: &ActiveModal,
    dock_margin: f32,
    framed: El,
    backdrop: El,
) -> El {
    let mut pos = el()
        .key(format!("luau-modal-pos:{}", modal.ext_id))
        .motion(rune::Spring::NONE)
        .child(framed.motion(rune::Spring::NONE));

    let root = match modal.spec.placement {
        ModalPlacement::Fullscreen => {
            pos = pos.w_full().h_full();
            col().key("luau-modal-root").w_full().h_full()
        }
        ModalPlacement::Center => col().key("luau-modal-root").w_full().h_full().center(),
        ModalPlacement::TopDock => {
            pos = pos.mt(dock_margin);
            col()
                .key("luau-modal-root")
                .w_full()
                .h_full()
                .items_center()
                .justify_start()
        }
        ModalPlacement::BottomDock => {
            pos = pos.mb(dock_margin);
            col()
                .key("luau-modal-root")
                .w_full()
                .h_full()
                .items_center()
                .justify_end()
        }
    };

    root.motion(rune::Spring::NONE).child(backdrop).child(pos)
}
