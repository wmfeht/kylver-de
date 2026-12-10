//! Click-through active-recording border HUD (`panel_id = "capture-hud"`).
//!
//! Mounted on `SurfaceLayer::Overlay` with `PanelRole::Hud` (strictly click-through in
//! `kylver-compositor` pointer hit-testing) and automatically shown/hidden by `ShellHost`
//! whenever `ShellSnapshot::capture.status.recording` flips.
//!
//! Renders crisp danger-red corner L-brackets framing the actively recorded screen region (or
//! full output perimeter) with `.instant_changes()` so recording incurs zero UI animation load.

use kylver_kit::look::KylverLook;
use kylver_services::ServiceSlice;
use kylver_shell_core::{
    CAPTURE_HUD_SURFACE_ID, ComponentHost, ShellComponent, SurfaceContext, SurfaceSpec,
};
use rune::{Cx, El, el};

/// Reactive slices subscribed to by [`CaptureHudSurface`].
pub const CAPTURE_HUD_SLICES: [ServiceSlice; 2] = [ServiceSlice::Capture, ServiceSlice::Theme];

/// Length of each corner L-bracket arm in logical pixels.
const BRACKET_LEN: f32 = 22.0;
/// Thickness of each corner L-bracket stroke in logical pixels.
const BRACKET_THICKNESS: f32 = 3.0;
/// Gap separating the HUD border outside the recorded region so the border never touches pixels.
const BRACKET_OUTSET: f32 = 3.0;

/// Click-through recording border HUD surface (`panel_id = "capture-hud"`).
#[derive(Debug, Default)]
pub struct CaptureHudSurface;

impl CaptureHudSurface {
    /// Creates a new [`CaptureHudSurface`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Returns the canonical panel identifier (`"capture-hud"`).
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
            .child(bracket_bar("tl-h", raw_x, raw_y, arm_w, t, danger))
            .child(bracket_bar("tl-v", raw_x, raw_y, t, arm_h, danger))
            // Top-right bracket
            .child(bracket_bar(
                "tr-h",
                raw_x + bw - arm_w,
                raw_y,
                arm_w,
                t,
                danger,
            ))
            .child(bracket_bar("tr-v", raw_x + bw - t, raw_y, t, arm_h, danger))
            // Bottom-left bracket
            .child(bracket_bar("bl-h", raw_x, raw_y + bh - t, arm_w, t, danger))
            .child(bracket_bar(
                "bl-v",
                raw_x,
                raw_y + bh - arm_h,
                t,
                arm_h,
                danger,
            ))
            // Bottom-right bracket
            .child(bracket_bar(
                "br-h",
                raw_x + bw - arm_w,
                raw_y + bh - t,
                arm_w,
                t,
                danger,
            ))
            .child(bracket_bar(
                "br-v",
                raw_x + bw - t,
                raw_y + bh - arm_h,
                t,
                arm_h,
                danger,
            ))
    }
}

fn bracket_bar(tag: &'static str, x: f32, y: f32, w: f32, h: f32, color: rune::Color) -> El {
    el().key(format!("capture-hud-{tag}"))
        .absolute(x, y)
        .w(w)
        .h(h)
        .fill(color)
        .instant_changes()
}
