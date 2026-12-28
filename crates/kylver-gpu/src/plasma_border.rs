// SPDX-License-Identifier: MIT

use crate::device::VulkanHostContext;
use crate::wgpu;
use rune::render::OFFSCREEN_FORMAT;
use rune_fx::{
    ElectricParams, ElectricStyle, FillAnchor, FillParams, FireParams, FireStyle, Fx, FxFrame,
    FxLayer, FxOptions, FxRenderer, FxSlot, LiquidMetalParams, Rgb, Shape,
};
use tracing::warn;

const MIN_FX_STORAGE_BUFFERS: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BorderFxKind {
    #[default]
    PlasmaLightning,
    Fire,
    LiquidMetal,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlasmaBorderDraw {
    pub kind: BorderFxKind,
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
    slot_ranges: Vec<(usize, usize)>,
    unsupported: bool,
}

impl std::fmt::Debug for PlasmaBorderPipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlasmaBorderPipeline")
            .field("initialized", &self.renderer.is_some())
            .field("slot_count", &self.slot_ranges.len())
            .field("unsupported", &self.unsupported)
            .finish()
    }
}

impl PlasmaBorderPipeline {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            renderer: None,
            slot_ranges: Vec::new(),
            unsupported: false,
        }
    }

    pub fn clear(&mut self) {
        self.slot_ranges.clear();
    }

    pub fn reset(&mut self) {
        self.renderer = None;
        self.slot_ranges.clear();
        self.unsupported = false;
    }

    fn ensure_renderer(&mut self, device: &wgpu::Device) -> Option<&mut FxRenderer> {
        if self.unsupported {
            return None;
        }
        if self.renderer.is_none() {
            let max_sb = device.limits().max_storage_buffers_per_shader_stage;
            if max_sb < MIN_FX_STORAGE_BUFFERS {
                self.unsupported = true;
                warn!(
                    max_storage_buffers = max_sb,
                    required = MIN_FX_STORAGE_BUFFERS,
                    "skipping GPU border fx: adapter lacks fragment storage buffers"
                );
                return None;
            }
            let mut fx = FxRenderer::new(device, OFFSCREEN_FORMAT, FxOptions { dither: true });
            fx.set_srgb_blend(true);
            self.renderer = Some(fx);
        }
        self.renderer.as_mut()
    }

    pub fn prepare(&mut self, req: PlasmaPrepare<'_>) {
        if req.effects.is_empty() {
            self.slot_ranges.clear();
            return;
        }
        let device = req.ctx.device();
        let queue = req.ctx.queue();
        let Some(renderer) = self.ensure_renderer(device) else {
            self.slot_ranges.clear();
            return;
        };

        let mut layers = Vec::with_capacity(req.effects.len() * 2);
        let mut slots = Vec::with_capacity(req.effects.len() * 2);
        let mut ranges = Vec::with_capacity(req.effects.len());
        for eff in req.effects {
            let start = layers.len();
            push_effect_layers(eff, &mut layers, &mut slots);
            ranges.push((start, layers.len()));
        }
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
        self.slot_ranges = ranges;
    }

    pub fn draw_slot(&self, pass: &mut wgpu::RenderPass<'_>, slot: usize) {
        let Some(renderer) = self.renderer.as_ref() else {
            return;
        };
        let Some(&(start, end)) = self.slot_ranges.get(slot) else {
            return;
        };
        for idx in start..end {
            renderer.draw_layer_in(pass, OFFSCREEN_FORMAT, [0.0, 0.0], idx);
        }
    }
}

fn push_effect_layers(eff: &PlasmaBorderDraw, layers: &mut Vec<FxLayer>, slots: &mut Vec<FxSlot>) {
    let shape = border_shape(eff.kind, eff.rect, eff.radii);
    let opacity = (finite_unit(eff.opacity) * finite_unit(eff.color[3])).clamp(0.0, 1.0);
    let time = finite_or(eff.time, 0.0).max(0.0);
    let seed = eff.seed.max(1);
    match eff.kind {
        BorderFxKind::PlasmaLightning => {
            layers.push(
                Fx::fire(plasma_params(eff))
                    .on(shape)
                    .at(time)
                    .seed(seed.wrapping_add(37))
                    .opacity(opacity),
            );
            layers.push(
                Fx::electric(electric_params(eff))
                    .on(shape)
                    .at(time)
                    .seed(seed.wrapping_add(41))
                    .opacity(opacity),
            );
            slots.push(FxSlot::default());
            slots.push(FxSlot::default());
        }
        BorderFxKind::Fire => {
            layers.push(
                Fx::fire(fire_top_params(eff))
                    .on(shape)
                    .at(time)
                    .seed(seed.wrapping_add(53))
                    .opacity(opacity),
            );
            slots.push(FxSlot::default());
        }
        BorderFxKind::LiquidMetal => {
            layers.push(
                Fx::fill(liquid_metal_params(eff))
                    .on(shape)
                    .at(time)
                    .seed(seed.wrapping_add(67))
                    .opacity(opacity),
            );
            slots.push(FxSlot::default());
        }
    }
}

fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

fn finite_unit(v: f32) -> f32 {
    finite_or(v, 0.0).clamp(0.0, 1.0)
}

fn srgb_to_linear(c: f32) -> f32 {
    let c = finite_unit(c);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_rgb(srgb: [f32; 3]) -> Rgb {
    Rgb([
        srgb_to_linear(srgb[0]),
        srgb_to_linear(srgb[1]),
        srgb_to_linear(srgb[2]),
    ])
}

fn border_shape(kind: BorderFxKind, rect: [f32; 4], radii: [f32; 4]) -> Shape {
    let x = finite_or(rect[0], 0.0);
    let y = finite_or(rect[1], 0.0);
    let w = finite_or(rect[2], 1.0).max(1.0);
    let h = finite_or(rect[3], 1.0).max(1.0);
    let max_r = (w.min(h) * 0.5).max(1.0);
    let raw_r = radii
        .into_iter()
        .fold(0.0_f32, |a, v| a.max(finite_or(v, 0.0).abs()));
    let min_r = if kind == BorderFxKind::LiquidMetal {
        0.0
    } else {
        2.0_f32.min(max_r)
    };
    // Keep a small minimum corner radius on plasma/fire so perimeter filament tangents stay smooth.
    let safe_r = raw_r.clamp(min_r, max_r);
    Shape::rounded(x, y, w, h, safe_r)
}

fn mix_srgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn plasma_palette(color: [f32; 4], is_light: bool) -> (Rgb, Rgb, Rgb, Rgb) {
    let c = [
        finite_unit(color[0]),
        finite_unit(color[1]),
        finite_unit(color[2]),
    ];
    let low = [
        (c[0] * 0.42).clamp(0.0, 1.0),
        (c[1] * 0.34).clamp(0.0, 1.0),
        (c[2] * 0.54 + 0.06).clamp(0.0, 1.0),
    ];
    let hot = mix_srgb(c, [1.0, 1.0, 1.0], if is_light { 0.68 } else { 0.82 });
    let cool = [
        (c[0] * 0.66).clamp(0.0, 1.0),
        (c[1] * 0.58).clamp(0.0, 1.0),
        (c[2] * 0.82 + 0.08).clamp(0.0, 1.0),
    ];
    (
        linear_rgb(low),
        linear_rgb(c),
        linear_rgb(hot),
        linear_rgb(cool),
    )
}

fn fire_palette(color: [f32; 4], is_light: bool) -> (Rgb, Rgb, Rgb) {
    let c = [
        finite_unit(color[0]),
        finite_unit(color[1]),
        finite_unit(color[2]),
    ];
    let low = [
        (c[0] * 0.45).clamp(0.0, 1.0),
        (c[1] * 0.30).clamp(0.0, 1.0),
        (c[2] * 0.32).clamp(0.0, 1.0),
    ];
    let hot = mix_srgb(c, [1.0, 0.96, 0.84], if is_light { 0.56 } else { 0.72 });
    (linear_rgb(low), linear_rgb(c), linear_rgb(hot))
}

fn liquid_metal_palette(color: [f32; 4]) -> (Rgb, Rgb) {
    let c = [
        finite_unit(color[0]),
        finite_unit(color[1]),
        finite_unit(color[2]),
    ];
    let luma = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let lift = ((0.52 - luma) / 0.52).clamp(0.0, 1.0) * 0.35;
    let tint = mix_srgb(c, [0.92, 0.94, 0.96], lift);
    let light = mix_srgb(c, [1.0, 1.0, 1.0], 0.80);
    (linear_rgb(tint), linear_rgb(light))
}

fn liquid_metal_params(eff: &PlasmaBorderDraw) -> FillParams {
    let (tint, light) = liquid_metal_palette(eff.color);
    let tube_w = finite_or(eff.thickness, 3.0).clamp(3.0, 16.0);
    let intensity = finite_or(eff.intensity, 1.0).clamp(0.0, 1.0);
    let style = LiquidMetalParams {
        tint,
        light,
        flow: 0.72,
        scale: 110.0,
        speed: 0.45,
        bevel: 10.0,
        dome: 0.55,
        angle: -0.18,
        iridescence: 0.10,
        contrast: if eff.is_light { 1.25 } else { 1.15 },
        anchor: FillAnchor::Element,
    };
    FillParams::from(style).border(tube_w).intensity(intensity)
}

fn thickness_factor(thickness: f32) -> f32 {
    let clamped = finite_or(thickness, 2.0).clamp(2.0, 16.0);
    ((clamped - 2.0) / 14.0).clamp(0.0, 1.0)
}

fn fire_top_params(eff: &PlasmaBorderDraw) -> FireParams {
    let (low, mid, hot) = fire_palette(eff.color, eff.is_light);
    let t = thickness_factor(eff.thickness);
    let intensity = finite_or(eff.intensity, 1.0).clamp(0.0, 3.0);
    FireParams {
        style: FireStyle::Top,
        low,
        mid,
        hot,
        height: 34.0 + t * 24.0,
        scale: 18.0 + t * 6.0,
        speed: 1.55,
        intensity: (if eff.is_light { 1.35 } else { 1.15 }) * intensity,
        embers: (14.0 + t * 12.0).round() as u32,
        ember_rise: 28.0 + t * 18.0,
        ember_size: 0.75 + t * 0.35,
        ember_life: 1.1,
        warp: 1.05,
        base_glow: 0.60,
        occlusion: if eff.is_light { 0.92 } else { 0.55 },
        swirl: 0.25,
        ..FireParams::default()
    }
}

fn plasma_params(eff: &PlasmaBorderDraw) -> FireParams {
    let (low, mid, hot, _) = plasma_palette(eff.color, eff.is_light);
    let base = FireParams::plasma();
    let t = thickness_factor(eff.thickness);
    let intensity = finite_or(eff.intensity, 1.0).clamp(0.0, 3.0);
    FireParams {
        low,
        mid,
        hot,
        height: 24.0 + t * 22.0,
        scale: 18.0,
        speed: 1.45,
        intensity: (if eff.is_light { 1.25 } else { 1.15 }) * intensity,
        warp: 1.1,
        sides: 0.62,
        base_glow: 0.72,
        occlusion: if eff.is_light { 0.90 } else { 0.55 },
        swirl: 0.95,
        ..base
    }
}

fn electric_params(eff: &PlasmaBorderDraw) -> ElectricParams {
    let (_, mid, hot, cool) = plasma_palette(eff.color, eff.is_light);
    let t = thickness_factor(eff.thickness);
    let intensity = finite_or(eff.intensity, 1.0).clamp(0.0, 3.0);
    ElectricParams {
        style: ElectricStyle::Border,
        color: mid,
        core: hot,
        cool,
        amplitude: 4.5 + t * 5.0,
        frequency: 2.6,
        speed: 3.8,
        core_width: 0.55 + t * 0.95,
        intensity: (if eff.is_light { 1.25 } else { 1.18 }) * intensity,
        glow: 5.0 + t * 4.5,
        forks: 0.72,
        flicker: 0.55,
        strands: 2,
        gap: 2.5 + t * 1.5,
        fork_len: 16.0 + t * 12.0,
        occlusion: if eff.is_light { 0.88 } else { 0.50 },
        zap: None,
    }
}
