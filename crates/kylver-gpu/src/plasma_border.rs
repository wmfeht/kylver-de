// SPDX-License-Identifier: MIT

use crate::device::VulkanHostContext;
use rune::render::OFFSCREEN_FORMAT;
use rune_fx::{
    ElectricParams, ElectricStyle, FireParams, Fx, FxFrame, FxOptions, FxRenderer, FxSlot, Rgb,
    Shape,
};

#[derive(Debug, Clone, PartialEq)]
pub struct PlasmaBorderDraw {
    pub rect: [f32; 4],
    pub radii: [f32; 4],
    pub color: [f32; 4],
    pub thickness: f32,
    pub opacity: f32,
    pub intensity: f32,
    pub time: f32,
    pub seed: u32,
    pub is_light: bool,
}

pub struct PlasmaPrepare<'a> {
    pub ctx: &'a VulkanHostContext,
    pub encoder: &'a mut wgpu::CommandEncoder,
    pub viewport: (u32, u32),
    pub effects: &'a [PlasmaBorderDraw],
}

#[derive(Default)]
pub struct PlasmaBorderPipeline {
    renderer: Option<FxRenderer>,
    layer_count: usize,
}

impl std::fmt::Debug for PlasmaBorderPipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlasmaBorderPipeline")
            .field("initialized", &self.renderer.is_some())
            .field("layer_count", &self.layer_count)
            .finish()
    }
}

impl PlasmaBorderPipeline {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            renderer: None,
            layer_count: 0,
        }
    }

    pub fn reset(&mut self) {
        self.renderer = None;
        self.layer_count = 0;
    }

    pub fn prepare(&mut self, req: PlasmaPrepare<'_>) {
        if req.effects.is_empty() {
            self.layer_count = 0;
            return;
        }
        let device = req.ctx.device();
        let queue = req.ctx.queue();
        let renderer = self.renderer.get_or_insert_with(|| {
            let mut fx = FxRenderer::new(device, OFFSCREEN_FORMAT, FxOptions { dither: true });
            fx.set_srgb_blend(true);
            fx
        });

        let mut layers = Vec::with_capacity(req.effects.len() * 2);
        let mut slots = Vec::with_capacity(req.effects.len() * 2);
        for eff in req.effects {
            let shape = border_shape(eff.rect, eff.radii);
            let opacity = eff.opacity.clamp(0.0, 1.0);
            let seed = eff.seed.max(1);
            layers.push(
                Fx::fire(plasma_params(eff))
                    .on(shape)
                    .at(eff.time)
                    .seed(seed.wrapping_add(37))
                    .opacity(opacity),
            );
            layers.push(
                Fx::electric(electric_params(eff))
                    .on(shape)
                    .at(eff.time)
                    .seed(seed.wrapping_add(41))
                    .opacity(opacity),
            );
            slots.push(FxSlot::default());
            slots.push(FxSlot::default());
        }
        self.layer_count = layers.len();
        renderer.prepare_with_encoder(
            device,
            queue,
            req.encoder,
            &FxFrame {
                viewport: [req.viewport.0.max(1), req.viewport.1.max(1)],
                scale: 1.0,
                layers: &layers,
                backdrop: None,
                sources: &[],
            },
            &slots,
        );
    }

    pub fn draw_slot(&self, pass: &mut wgpu::RenderPass<'_>, slot: usize) {
        let Some(renderer) = self.renderer.as_ref() else {
            return;
        };
        let first = slot.saturating_mul(2);
        if first + 1 >= self.layer_count {
            return;
        }
        renderer.draw_layer_in(pass, OFFSCREEN_FORMAT, [0.0, 0.0], first);
        renderer.draw_layer_in(pass, OFFSCREEN_FORMAT, [0.0, 0.0], first + 1);
    }
}

fn border_shape([x, y, w, h]: [f32; 4], radii: [f32; 4]) -> Shape {
    let w = w.max(1.0);
    let h = h.max(1.0);
    let max_r = (w.min(h) * 0.5).max(1.0);
    let raw_r = radii.into_iter().fold(0.0_f32, |a, v| a.max(v.abs()));
    // Keep a small minimum corner radius so perimeter filament tangents stay smooth.
    let safe_r = raw_r.clamp(2.0_f32.min(max_r), max_r);
    Shape::rounded(x, y, w, h, safe_r)
}

fn mix_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    Rgb([
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ])
}

fn plasma_palette(color: [f32; 4], is_light: bool) -> (Rgb, Rgb, Rgb, Rgb) {
    let c = [
        color[0].clamp(0.0, 1.0),
        color[1].clamp(0.0, 1.0),
        color[2].clamp(0.0, 1.0),
    ];
    let low = Rgb([
        (c[0] * 0.34 + 0.10).clamp(0.0, 1.0),
        (c[1] * 0.24 + 0.05).clamp(0.0, 1.0),
        (c[2] * 0.55 + 0.24).clamp(0.0, 1.0),
    ]);
    let mid = Rgb(c);
    let hot = mix_rgb(c, [1.0, 1.0, 1.0], if is_light { 0.68 } else { 0.80 });
    let cool = Rgb([
        (c[0] * 0.55 + 0.14).clamp(0.0, 1.0),
        (c[1] * 0.42 + 0.08).clamp(0.0, 1.0),
        (c[2] * 0.80 + 0.20).clamp(0.0, 1.0),
    ]);
    (low, mid, hot, cool)
}

fn plasma_params(eff: &PlasmaBorderDraw) -> FireParams {
    let (low, mid, hot, _) = plasma_palette(eff.color, eff.is_light);
    let base = FireParams::plasma();
    let thickness = eff.thickness.clamp(0.5, 16.0);
    FireParams {
        low,
        mid,
        hot,
        height: (26.0 + thickness * 2.2).clamp(24.0, 44.0),
        scale: 18.0,
        speed: 1.45,
        intensity: (if eff.is_light { 1.25 } else { 1.08 }) * eff.intensity.max(0.0),
        warp: 1.1,
        sides: 0.62,
        base_glow: 0.72,
        occlusion: if eff.is_light { 0.88 } else { 0.28 },
        swirl: 0.95,
        ..base
    }
}

fn electric_params(eff: &PlasmaBorderDraw) -> ElectricParams {
    let (_, mid, hot, cool) = plasma_palette(eff.color, eff.is_light);
    let thickness = eff.thickness.clamp(0.5, 16.0);
    ElectricParams {
        style: ElectricStyle::Border,
        color: mid,
        core: hot,
        cool,
        amplitude: (4.8 + thickness * 0.65).clamp(4.0, 10.0),
        frequency: 2.6,
        speed: 3.8,
        core_width: (0.55 + thickness * 0.12).clamp(0.55, 1.5),
        intensity: (if eff.is_light { 1.25 } else { 1.12 }) * eff.intensity.max(0.0),
        glow: (5.5 + thickness * 0.55).clamp(5.0, 10.0),
        forks: 0.72,
        flicker: 0.55,
        strands: 2,
        gap: 2.5,
        fork_len: (20.0 + thickness * 1.4).clamp(18.0, 30.0),
        occlusion: if eff.is_light { 0.85 } else { 0.18 },
        zap: None,
    }
}
