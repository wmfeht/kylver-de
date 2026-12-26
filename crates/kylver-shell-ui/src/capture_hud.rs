// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use kylver_services::ServiceSlice;
use kylver_shell_core::{
    CAPTURE_HUD_SURFACE_ID, ComponentHost, ShellComponent, SurfaceContext, SurfaceSpec,
};
use rune::{Cx, El, el};

pub const CAPTURE_HUD_SLICES: [ServiceSlice; 2] = [ServiceSlice::Capture, ServiceSlice::Theme];

const BRACKET_LEN: f32 = 22.0;
const BRACKET_THICKNESS: f32 = 3.0;
const BRACKET_OUTSET: f32 = 3.0;

#[derive(Debug, Default)]
pub struct CaptureHudSurface;

impl CaptureHudSurface {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    #[must_use]
    pub const fn panel_id() -> &'static str {
        CAPTURE_HUD_SURFACE_ID
    }
}

impl ShellComponent for CaptureHudSurface {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec::capture_hud()
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        &CAPTURE_HUD_SLICES
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        let (vw, vh) = ctx.logical_size;
        let status = &ctx.snapshot.capture.status;
        if !status.recording {
            return el().key("capture-hud-empty").w(vw).h(vh).instant_changes();
        }

        let look = KylverLook::from_tokens(&ctx.snapshot.theme.tokens);
        let danger = look.border_danger;
        let subtle_border = look.kit.alpha(danger, 0.35);

        let [rx, ry, rw, rh] =
            status
                .region
                .unwrap_or([0, 0, vw.round() as i32, vh.round() as i32]);

        let raw_x = (rx as f32 - BRACKET_OUTSET).max(0.0);
        let raw_y = (ry as f32 - BRACKET_OUTSET).max(0.0);
        let max_x = ((rx + rw) as f32 + BRACKET_OUTSET).min(vw);
        let max_y = ((ry + rh) as f32 + BRACKET_OUTSET).min(vh);
        let bw = (max_x - raw_x).max(BRACKET_THICKNESS * 2.0);
        let bh = (max_y - raw_y).max(BRACKET_THICKNESS * 2.0);

        let arm_w = BRACKET_LEN.min(bw * 0.4);
        let arm_h = BRACKET_LEN.min(bh * 0.4);
        let t = BRACKET_THICKNESS;
        let horizontal = (arm_w, t);
        let vertical = (t, arm_h);
        let right = raw_x + bw;
        let bottom = raw_y + bh;
        let bar = |tag, position, size| bracket_bar(tag, position, size, danger);

        el().key("capture-hud-root")
            .w(vw)
            .h(vh)
            .instant_changes()
            // Subtle 1px perimeter outline
            .child(
                el().key("capture-hud-outline")
                    .absolute(raw_x, raw_y)
                    .w(bw)
                    .h(bh)
                    .border(1.0, subtle_border)
                    .instant_changes(),
            )
            // Top-left bracket
            .child(bar("tl-h", (raw_x, raw_y), horizontal))
            .child(bar("tl-v", (raw_x, raw_y), vertical))
            // Top-right bracket
            .child(bar("tr-h", (right - arm_w, raw_y), horizontal))
            .child(bar("tr-v", (right - t, raw_y), vertical))
            // Bottom-left bracket
            .child(bar("bl-h", (raw_x, bottom - t), horizontal))
            .child(bar("bl-v", (raw_x, bottom - arm_h), vertical))
            // Bottom-right bracket
            .child(bar("br-h", (right - arm_w, bottom - t), horizontal))
            .child(bar("br-v", (right - t, bottom - arm_h), vertical))
    }
}

fn bracket_bar(
    tag: &'static str,
    (x, y): (f32, f32),
    (w, h): (f32, f32),
    color: rune::Color,
) -> El {
    el().key(format!("capture-hud-{tag}"))
        .absolute(x, y)
        .w(w)
        .h(h)
        .fill(color)
        .instant_changes()
}
