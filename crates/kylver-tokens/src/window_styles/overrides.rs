// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

use super::{
    BorderEdges, BorderEffect, BorderPlacement, BorderStyleConfig, GlowLayerConfig, GlowPlacement,
    GlowStyleConfig, ShadowLayerConfig, ShadowStyleConfig, StyleColorRef, WindowStateStyleConfig,
    WindowStyleState, clamp_finite,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowStyleField {
    UseAtRest,
    BorderEnabled,
    BorderColor,
    BorderThickness,
    BorderOpacity,
    BorderPlacement,
    BorderEdges,
    BorderEffect,
    GlowEnabled,
    GlowColor(usize),
    GlowPlacement(usize),
    GlowOpacity(usize),
    GlowBlur(usize),
    GlowSpread(usize),
    ShadowEnabled,
    ShadowColor(usize),
    ShadowOpacity(usize),
    ShadowBlur(usize),
    ShadowSpread(usize),
    ShadowOffsetX(usize),
    ShadowOffsetY(usize),
}

impl WindowStyleField {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::UseAtRest => "Use At rest style",
            Self::BorderEnabled => "border toggle",
            Self::BorderColor => "border color",
            Self::BorderThickness => "border thickness",
            Self::BorderOpacity => "border opacity",
            Self::BorderPlacement => "border placement",
            Self::BorderEdges => "border edges",
            Self::BorderEffect => "border effect",
            Self::GlowEnabled => "glow toggle",
            Self::GlowColor(_) => "glow color",
            Self::GlowPlacement(_) => "glow placement",
            Self::GlowOpacity(_) => "glow opacity",
            Self::GlowBlur(_) => "glow blur",
            Self::GlowSpread(_) => "glow spread",
            Self::ShadowEnabled => "shadow toggle",
            Self::ShadowColor(_) => "shadow color",
            Self::ShadowOpacity(_) => "shadow opacity",
            Self::ShadowBlur(_) => "shadow blur",
            Self::ShadowSpread(_) => "shadow spread",
            Self::ShadowOffsetX(_) => "shadow offset X",
            Self::ShadowOffsetY(_) => "shadow offset Y",
        }
    }

    #[must_use]
    pub fn slug(self) -> String {
        match self {
            Self::UseAtRest => "use-at-rest".to_owned(),
            Self::BorderEnabled => "border-enabled".to_owned(),
            Self::BorderColor => "border-color".to_owned(),
            Self::BorderThickness => "border-thickness".to_owned(),
            Self::BorderOpacity => "border-opacity".to_owned(),
            Self::BorderPlacement => "border-placement".to_owned(),
            Self::BorderEdges => "border-edges".to_owned(),
            Self::BorderEffect => "border-effect".to_owned(),
            Self::GlowEnabled => "glow-enabled".to_owned(),
            Self::GlowColor(i) => format!("glow-color-{i}"),
            Self::GlowPlacement(i) => format!("glow-placement-{i}"),
            Self::GlowOpacity(i) => format!("glow-opacity-{i}"),
            Self::GlowBlur(i) => format!("glow-blur-{i}"),
            Self::GlowSpread(i) => format!("glow-spread-{i}"),
            Self::ShadowEnabled => "shadow-enabled".to_owned(),
            Self::ShadowColor(i) => format!("shadow-color-{i}"),
            Self::ShadowOpacity(i) => format!("shadow-opacity-{i}"),
            Self::ShadowBlur(i) => format!("shadow-blur-{i}"),
            Self::ShadowSpread(i) => format!("shadow-spread-{i}"),
            Self::ShadowOffsetX(i) => format!("shadow-offset-x-{i}"),
            Self::ShadowOffsetY(i) => format!("shadow-offset-y-{i}"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BorderStyleOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<StyleColorRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thickness: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placement: Option<BorderPlacement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edges: Option<BorderEdges>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effect: Option<BorderEffect>,
}

fn merge_opt<T: Clone>(dst: &mut Option<T>, src: &Option<T>) {
    if let Some(val) = src {
        *dst = Some(val.clone());
    }
}

fn prune_opt<T>(slot: &mut Option<T>, prune: impl FnOnce(&mut T), is_empty: impl Fn(&T) -> bool) {
    if let Some(val) = slot.as_mut() {
        prune(val);
        if is_empty(val) {
            *slot = None;
        }
    }
}

fn prune_eq<T: PartialEq>(opt: &mut Option<T>, base: &T) {
    if opt.as_ref().is_some_and(|v| v == base) {
        *opt = None;
    }
}

fn prune_f32(opt: &mut Option<f32>, base: f32) {
    if opt.is_some_and(|v| (v - base).abs() <= 1e-4) {
        *opt = None;
    }
}

fn push_diff<T: PartialEq>(
    opt: &Option<T>,
    base: &T,
    field: WindowStyleField,
    out: &mut Vec<WindowStyleField>,
) {
    if opt.as_ref().is_some_and(|v| v != base) {
        out.push(field);
    }
}

fn push_diff_f32(
    opt: Option<f32>,
    base: f32,
    field: WindowStyleField,
    out: &mut Vec<WindowStyleField>,
) {
    if opt.is_some_and(|v| (v - base).abs() > 1e-4) {
        out.push(field);
    }
}

fn apply_layers_with<Base: Clone + Default>(
    enabled: bool,
    base_layers: &[Base],
    override_len: usize,
    mut apply: impl FnMut(usize, &Base) -> Base,
) -> Vec<Base> {
    let mut defaults = base_layers.to_vec();
    if enabled && defaults.is_empty() {
        defaults.push(Base::default());
    }
    let count = defaults.len().max(override_len);
    (0..count)
        .map(|idx| {
            let fallback = defaults.get(idx).cloned().unwrap_or_default();
            apply(idx, &fallback)
        })
        .collect()
}

fn collect_layers_with<Base: Clone + Default>(
    base_layers: &[Base],
    count: usize,
    mut collect: impl FnMut(usize, &Base),
) {
    for idx in 0..count {
        let fallback = base_layers.get(idx).cloned().unwrap_or_default();
        collect(idx, &fallback);
    }
}

impl BorderStyleOverride {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.color.is_none()
            && self.thickness.is_none()
            && self.opacity.is_none()
            && self.placement.is_none()
            && self.edges.is_none()
            && self.effect.is_none()
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            enabled: self.enabled,
            color: self.color.map(StyleColorRef::normalized),
            thickness: self.thickness.map(|v| clamp_finite(v, 0.0, 16.0, 2.0)),
            opacity: self.opacity.map(|v| clamp_finite(v, 0.0, 1.0, 1.0)),
            placement: self.placement,
            edges: self.edges,
            effect: self.effect,
        }
    }

    pub fn merge_from(&mut self, other: &Self) {
        merge_opt(&mut self.enabled, &other.enabled);
        merge_opt(&mut self.color, &other.color);
        merge_opt(&mut self.thickness, &other.thickness);
        merge_opt(&mut self.opacity, &other.opacity);
        merge_opt(&mut self.placement, &other.placement);
        merge_opt(&mut self.edges, &other.edges);
        merge_opt(&mut self.effect, &other.effect);
    }

    #[must_use]
    pub fn apply_to(&self, base: &BorderStyleConfig) -> BorderStyleConfig {
        BorderStyleConfig {
            enabled: self.enabled.unwrap_or(base.enabled),
            color: self.color.clone().unwrap_or_else(|| base.color.clone()),
            thickness: self.thickness.unwrap_or(base.thickness),
            opacity: self.opacity.unwrap_or(base.opacity),
            placement: self.placement.unwrap_or(base.placement),
            edges: self.edges.unwrap_or(base.edges),
            effect: self.effect.unwrap_or(base.effect),
        }
        .normalized()
    }

    pub fn collect_overridden_fields(
        &self,
        base: &BorderStyleConfig,
        out: &mut Vec<WindowStyleField>,
    ) {
        push_diff(
            &self.enabled,
            &base.enabled,
            WindowStyleField::BorderEnabled,
            out,
        );
        push_diff(&self.color, &base.color, WindowStyleField::BorderColor, out);
        push_diff_f32(
            self.thickness,
            base.thickness,
            WindowStyleField::BorderThickness,
            out,
        );
        push_diff_f32(
            self.opacity,
            base.opacity,
            WindowStyleField::BorderOpacity,
            out,
        );
        push_diff(
            &self.placement,
            &base.placement,
            WindowStyleField::BorderPlacement,
            out,
        );
        push_diff(&self.edges, &base.edges, WindowStyleField::BorderEdges, out);
        push_diff(
            &self.effect,
            &base.effect,
            WindowStyleField::BorderEffect,
            out,
        );
    }

    pub fn prune_matching_defaults(&mut self, base: &BorderStyleConfig) {
        prune_eq(&mut self.enabled, &base.enabled);
        prune_eq(&mut self.color, &base.color);
        prune_f32(&mut self.thickness, base.thickness);
        prune_f32(&mut self.opacity, base.opacity);
        prune_eq(&mut self.placement, &base.placement);
        prune_eq(&mut self.edges, &base.edges);
        prune_eq(&mut self.effect, &base.effect);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlowLayerOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<StyleColorRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placement: Option<GlowPlacement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blur: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spread: Option<f32>,
}

impl GlowLayerOverride {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.color.is_none()
            && self.placement.is_none()
            && self.opacity.is_none()
            && self.blur.is_none()
            && self.spread.is_none()
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            color: self.color.map(StyleColorRef::normalized),
            placement: self.placement,
            opacity: self.opacity.map(|v| clamp_finite(v, 0.0, 1.0, 0.26)),
            blur: self.blur.map(|v| clamp_finite(v, 0.0, 64.0, 18.0)),
            spread: self.spread.map(|v| clamp_finite(v, -16.0, 32.0, 0.0)),
        }
    }

    pub fn merge_from(&mut self, other: &Self) {
        merge_opt(&mut self.color, &other.color);
        merge_opt(&mut self.placement, &other.placement);
        merge_opt(&mut self.opacity, &other.opacity);
        merge_opt(&mut self.blur, &other.blur);
        merge_opt(&mut self.spread, &other.spread);
    }

    #[must_use]
    pub fn apply_to(&self, base: &GlowLayerConfig) -> GlowLayerConfig {
        GlowLayerConfig {
            color: self.color.clone().unwrap_or_else(|| base.color.clone()),
            placement: self.placement.unwrap_or(base.placement),
            opacity: self.opacity.unwrap_or(base.opacity),
            blur: self.blur.unwrap_or(base.blur),
            spread: self.spread.unwrap_or(base.spread),
        }
        .normalized()
    }

    pub fn collect_overridden_fields(
        &self,
        index: usize,
        base: &GlowLayerConfig,
        out: &mut Vec<WindowStyleField>,
    ) {
        push_diff(
            &self.color,
            &base.color,
            WindowStyleField::GlowColor(index),
            out,
        );
        push_diff(
            &self.placement,
            &base.placement,
            WindowStyleField::GlowPlacement(index),
            out,
        );
        push_diff_f32(
            self.opacity,
            base.opacity,
            WindowStyleField::GlowOpacity(index),
            out,
        );
        push_diff_f32(self.blur, base.blur, WindowStyleField::GlowBlur(index), out);
        push_diff_f32(
            self.spread,
            base.spread,
            WindowStyleField::GlowSpread(index),
            out,
        );
    }

    pub fn prune_matching_defaults(&mut self, base: &GlowLayerConfig) {
        prune_eq(&mut self.color, &base.color);
        prune_eq(&mut self.placement, &base.placement);
        prune_f32(&mut self.opacity, base.opacity);
        prune_f32(&mut self.blur, base.blur);
        prune_f32(&mut self.spread, base.spread);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlowStyleOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outer: Option<GlowLayerOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inner: Option<GlowLayerOverride>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<GlowLayerOverride>,
}

impl GlowStyleOverride {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.outer.as_ref().is_none_or(GlowLayerOverride::is_empty)
            && self.inner.as_ref().is_none_or(GlowLayerOverride::is_empty)
            && self.layers.iter().all(GlowLayerOverride::is_empty)
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        let outer = self
            .outer
            .map(GlowLayerOverride::normalized)
            .filter(|o| !o.is_empty());
        let inner = self
            .inner
            .map(GlowLayerOverride::normalized)
            .filter(|o| !o.is_empty());
        let mut layers: Vec<GlowLayerOverride> = self
            .layers
            .into_iter()
            .map(GlowLayerOverride::normalized)
            .collect();
        while layers.last().is_some_and(GlowLayerOverride::is_empty) {
            layers.pop();
        }
        Self {
            enabled: self.enabled,
            outer,
            inner,
            layers,
        }
    }

    pub fn merge_from(&mut self, other: &Self) {
        if let Some(v) = other.enabled {
            self.enabled = Some(v);
        }
        if let Some(ref outer) = other.outer {
            self.outer
                .get_or_insert_with(GlowLayerOverride::default)
                .merge_from(outer);
        }
        if let Some(ref inner) = other.inner {
            self.inner
                .get_or_insert_with(GlowLayerOverride::default)
                .merge_from(inner);
        }
        for (idx, layer) in other.layers.iter().enumerate() {
            if layer.is_empty() {
                continue;
            }
            if self.layers.len() <= idx {
                self.layers.resize_with(idx + 1, GlowLayerOverride::default);
            }
            self.layers[idx].merge_from(layer);
        }
    }

    #[must_use]
    pub fn effective_layer_override(
        &self,
        index: usize,
        base_placement: GlowPlacement,
    ) -> GlowLayerOverride {
        let mut merged = GlowLayerOverride::default();
        let named_slot = match (index, base_placement) {
            (0, GlowPlacement::Outer) => self.outer.as_ref(),
            (_, GlowPlacement::Inner) => self.inner.as_ref(),
            _ => None,
        };
        if let Some(slot) = named_slot {
            merged.merge_from(slot);
        }
        if let Some(layer) = self.layers.get(index) {
            merged.merge_from(layer);
        }
        merged
    }

    #[must_use]
    pub fn resolved_layer_fallbacks(&self, base: &GlowStyleConfig) -> Vec<GlowLayerConfig> {
        let mut defaults = base.layers.clone();
        let has_inner_base = defaults.iter().any(|l| l.placement == GlowPlacement::Inner);
        if self.inner.is_some() && !has_inner_base {
            let has_outer_slot = self.outer.is_some()
                || self
                    .layers
                    .first()
                    .is_some_and(|l| !l.is_empty() && l.placement != Some(GlowPlacement::Inner));
            if defaults.is_empty() && has_outer_slot {
                defaults.push(GlowLayerConfig::default());
            }
            defaults.push(GlowLayerConfig {
                placement: GlowPlacement::Inner,
                ..GlowLayerConfig::default()
            });
        }
        defaults
    }

    pub fn layer_override_mut(&mut self, index: usize) -> &mut GlowLayerOverride {
        if self.layers.len() <= index {
            self.layers
                .resize_with(index + 1, GlowLayerOverride::default);
        }
        &mut self.layers[index]
    }

    #[must_use]
    pub fn apply_to(&self, base: &GlowStyleConfig) -> GlowStyleConfig {
        let enabled = self.enabled.unwrap_or(base.enabled);
        let fallbacks = self.resolved_layer_fallbacks(base);
        let layers = apply_layers_with(enabled, &fallbacks, self.layers.len(), |idx, fallback| {
            self.effective_layer_override(idx, fallback.placement)
                .apply_to(fallback)
        });
        GlowStyleConfig { enabled, layers }.normalized()
    }

    pub fn collect_overridden_fields(
        &self,
        base: &GlowStyleConfig,
        out: &mut Vec<WindowStyleField>,
    ) {
        push_diff(
            &self.enabled,
            &base.enabled,
            WindowStyleField::GlowEnabled,
            out,
        );
        let fallbacks = self.resolved_layer_fallbacks(base);
        let named_count = usize::from(self.outer.is_some()) + usize::from(self.inner.is_some());
        let count = fallbacks.len().max(self.layers.len()).max(named_count);
        collect_layers_with(&fallbacks, count, |idx, fallback| {
            self.effective_layer_override(idx, fallback.placement)
                .collect_overridden_fields(idx, fallback, out);
        });
    }

    pub fn prune_matching_defaults(&mut self, base: &GlowStyleConfig) {
        prune_eq(&mut self.enabled, &base.enabled);
        let default_layer = GlowLayerConfig::default();
        let inner_default = GlowLayerConfig {
            placement: GlowPlacement::Inner,
            ..GlowLayerConfig::default()
        };
        let fallbacks = self.resolved_layer_fallbacks(base);
        let outer_fb = fallbacks.first().unwrap_or(&default_layer);
        let inner_fb = fallbacks
            .iter()
            .find(|l| l.placement == GlowPlacement::Inner)
            .unwrap_or(&inner_default);
        prune_opt(
            &mut self.outer,
            |o| o.prune_matching_defaults(outer_fb),
            GlowLayerOverride::is_empty,
        );
        prune_opt(
            &mut self.inner,
            |i| i.prune_matching_defaults(inner_fb),
            GlowLayerOverride::is_empty,
        );
        for (idx, layer) in self.layers.iter_mut().enumerate() {
            let fallback = fallbacks.get(idx).unwrap_or(&default_layer);
            layer.prune_matching_defaults(fallback);
        }
        while self.layers.last().is_some_and(GlowLayerOverride::is_empty) {
            self.layers.pop();
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShadowLayerOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<StyleColorRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blur: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spread: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset_x: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset_y: Option<f32>,
}

impl ShadowLayerOverride {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.color.is_none()
            && self.opacity.is_none()
            && self.blur.is_none()
            && self.spread.is_none()
            && self.offset_x.is_none()
            && self.offset_y.is_none()
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            color: self.color.map(StyleColorRef::normalized),
            opacity: self.opacity.map(|v| clamp_finite(v, 0.0, 1.0, 0.38)),
            blur: self.blur.map(|v| clamp_finite(v, 0.0, 96.0, 20.0)),
            spread: self.spread.map(|v| clamp_finite(v, -24.0, 32.0, 0.0)),
            offset_x: self.offset_x.map(|v| clamp_finite(v, -48.0, 48.0, 0.0)),
            offset_y: self.offset_y.map(|v| clamp_finite(v, -48.0, 48.0, 8.0)),
        }
    }

    pub fn merge_from(&mut self, other: &Self) {
        merge_opt(&mut self.color, &other.color);
        merge_opt(&mut self.opacity, &other.opacity);
        merge_opt(&mut self.blur, &other.blur);
        merge_opt(&mut self.spread, &other.spread);
        merge_opt(&mut self.offset_x, &other.offset_x);
        merge_opt(&mut self.offset_y, &other.offset_y);
    }

    #[must_use]
    pub fn apply_to(&self, base: &ShadowLayerConfig) -> ShadowLayerConfig {
        ShadowLayerConfig {
            color: self.color.clone().unwrap_or_else(|| base.color.clone()),
            opacity: self.opacity.unwrap_or(base.opacity),
            blur: self.blur.unwrap_or(base.blur),
            spread: self.spread.unwrap_or(base.spread),
            offset_x: self.offset_x.unwrap_or(base.offset_x),
            offset_y: self.offset_y.unwrap_or(base.offset_y),
        }
        .normalized()
    }

    pub fn collect_overridden_fields(
        &self,
        index: usize,
        base: &ShadowLayerConfig,
        out: &mut Vec<WindowStyleField>,
    ) {
        push_diff(
            &self.color,
            &base.color,
            WindowStyleField::ShadowColor(index),
            out,
        );
        push_diff_f32(
            self.opacity,
            base.opacity,
            WindowStyleField::ShadowOpacity(index),
            out,
        );
        push_diff_f32(
            self.blur,
            base.blur,
            WindowStyleField::ShadowBlur(index),
            out,
        );
        push_diff_f32(
            self.spread,
            base.spread,
            WindowStyleField::ShadowSpread(index),
            out,
        );
        push_diff_f32(
            self.offset_x,
            base.offset_x,
            WindowStyleField::ShadowOffsetX(index),
            out,
        );
        push_diff_f32(
            self.offset_y,
            base.offset_y,
            WindowStyleField::ShadowOffsetY(index),
            out,
        );
    }

    pub fn prune_matching_defaults(&mut self, base: &ShadowLayerConfig) {
        prune_eq(&mut self.color, &base.color);
        prune_f32(&mut self.opacity, base.opacity);
        prune_f32(&mut self.blur, base.blur);
        prune_f32(&mut self.spread, base.spread);
        prune_f32(&mut self.offset_x, base.offset_x);
        prune_f32(&mut self.offset_y, base.offset_y);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShadowStyleOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(flatten)]
    pub primary: ShadowLayerOverride,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<ShadowLayerOverride>,
}

impl ShadowStyleOverride {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.primary.is_empty()
            && self.layers.iter().all(ShadowLayerOverride::is_empty)
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        let primary = self.primary.normalized();
        let mut layers: Vec<ShadowLayerOverride> = self
            .layers
            .into_iter()
            .map(ShadowLayerOverride::normalized)
            .collect();
        while layers.last().is_some_and(ShadowLayerOverride::is_empty) {
            layers.pop();
        }
        Self {
            enabled: self.enabled,
            primary,
            layers,
        }
    }

    pub fn merge_from(&mut self, other: &Self) {
        if let Some(v) = other.enabled {
            self.enabled = Some(v);
        }
        self.primary.merge_from(&other.primary);
        for (idx, layer) in other.layers.iter().enumerate() {
            if layer.is_empty() {
                continue;
            }
            if self.layers.len() <= idx {
                self.layers
                    .resize_with(idx + 1, ShadowLayerOverride::default);
            }
            self.layers[idx].merge_from(layer);
        }
    }

    #[must_use]
    pub fn effective_layer_override(&self, index: usize) -> ShadowLayerOverride {
        let mut merged = ShadowLayerOverride::default();
        if index == 0 {
            merged.merge_from(&self.primary);
        }
        if let Some(layer) = self.layers.get(index) {
            merged.merge_from(layer);
        }
        merged
    }

    #[must_use]
    pub fn apply_to(&self, base: &ShadowStyleConfig) -> ShadowStyleConfig {
        let enabled = self.enabled.unwrap_or(base.enabled);
        let layers =
            apply_layers_with(enabled, &base.layers, self.layers.len(), |idx, fallback| {
                self.effective_layer_override(idx).apply_to(fallback)
            });
        ShadowStyleConfig { enabled, layers }.normalized()
    }

    pub fn collect_overridden_fields(
        &self,
        base: &ShadowStyleConfig,
        out: &mut Vec<WindowStyleField>,
    ) {
        push_diff(
            &self.enabled,
            &base.enabled,
            WindowStyleField::ShadowEnabled,
            out,
        );
        let count = base.layers.len().max(self.layers.len()).max(1);
        collect_layers_with(&base.layers, count, |idx, fallback| {
            self.effective_layer_override(idx)
                .collect_overridden_fields(idx, fallback, out);
        });
    }

    pub fn prune_matching_defaults(&mut self, base: &ShadowStyleConfig) {
        prune_eq(&mut self.enabled, &base.enabled);
        let default_layer = ShadowLayerConfig::default();
        let primary_base = base.layers.first().unwrap_or(&default_layer);
        self.primary.prune_matching_defaults(primary_base);
        for (idx, layer) in self.layers.iter_mut().enumerate() {
            let fallback = base.layers.get(idx).unwrap_or(&default_layer);
            layer.prune_matching_defaults(fallback);
        }
        while self
            .layers
            .last()
            .is_some_and(ShadowLayerOverride::is_empty)
        {
            self.layers.pop();
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowStateStyleOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_at_rest: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border: Option<BorderStyleOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glow: Option<GlowStyleOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow: Option<ShadowStyleOverride>,
}

impl WindowStateStyleOverride {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.use_at_rest.is_none()
            && self
                .border
                .as_ref()
                .is_none_or(BorderStyleOverride::is_empty)
            && self.glow.as_ref().is_none_or(GlowStyleOverride::is_empty)
            && self
                .shadow
                .as_ref()
                .is_none_or(ShadowStyleOverride::is_empty)
    }

    #[must_use]
    pub fn normalized(self, state: WindowStyleState) -> Self {
        Self {
            use_at_rest: state
                .can_use_at_rest()
                .then_some(self.use_at_rest)
                .flatten(),
            border: self
                .border
                .map(BorderStyleOverride::normalized)
                .filter(|b| !b.is_empty()),
            glow: self
                .glow
                .map(GlowStyleOverride::normalized)
                .filter(|g| !g.is_empty()),
            shadow: self
                .shadow
                .map(ShadowStyleOverride::normalized)
                .filter(|s| !s.is_empty()),
        }
    }

    pub fn merge_from(&mut self, other: &Self) {
        if let Some(v) = other.use_at_rest {
            self.use_at_rest = Some(v);
        }
        if let Some(ref b) = other.border {
            self.border
                .get_or_insert_with(BorderStyleOverride::default)
                .merge_from(b);
        }
        if let Some(ref g) = other.glow {
            self.glow
                .get_or_insert_with(GlowStyleOverride::default)
                .merge_from(g);
        }
        if let Some(ref s) = other.shadow {
            self.shadow
                .get_or_insert_with(ShadowStyleOverride::default)
                .merge_from(s);
        }
    }

    #[must_use]
    pub fn overridden_fields(
        &self,
        state: WindowStyleState,
        base: &WindowStateStyleConfig,
    ) -> Vec<WindowStyleField> {
        let mut fields = Vec::new();
        if state.can_use_at_rest() && self.use_at_rest.is_some_and(|v| v != base.use_at_rest) {
            fields.push(WindowStyleField::UseAtRest);
        }
        if let Some(ref border) = self.border {
            border.collect_overridden_fields(&base.border, &mut fields);
        }
        if let Some(ref glow) = self.glow {
            glow.collect_overridden_fields(&base.glow, &mut fields);
        }
        if let Some(ref shadow) = self.shadow {
            shadow.collect_overridden_fields(&base.shadow, &mut fields);
        }
        fields
    }

    #[must_use]
    pub fn has_effective_changes(
        &self,
        state: WindowStyleState,
        base: &WindowStateStyleConfig,
    ) -> bool {
        !self.overridden_fields(state, base).is_empty()
    }

    pub fn prune_matching_defaults(
        &mut self,
        state: WindowStyleState,
        base: &WindowStateStyleConfig,
    ) {
        if !state.can_use_at_rest() || self.use_at_rest == Some(base.use_at_rest) {
            self.use_at_rest = None;
        }
        prune_opt(
            &mut self.border,
            |b| b.prune_matching_defaults(&base.border),
            BorderStyleOverride::is_empty,
        );
        prune_opt(
            &mut self.glow,
            |g| g.prune_matching_defaults(&base.glow),
            GlowStyleOverride::is_empty,
        );
        prune_opt(
            &mut self.shadow,
            |s| s.prune_matching_defaults(&base.shadow),
            ShadowStyleOverride::is_empty,
        );
    }

    pub fn reset_field(&mut self, field: WindowStyleField) {
        self.reset_field_with_base(field, None);
    }

    pub fn reset_field_with_base(
        &mut self,
        field: WindowStyleField,
        base: Option<&WindowStateStyleConfig>,
    ) {
        match field {
            WindowStyleField::UseAtRest => self.use_at_rest = None,
            WindowStyleField::BorderEnabled
            | WindowStyleField::BorderColor
            | WindowStyleField::BorderThickness
            | WindowStyleField::BorderOpacity
            | WindowStyleField::BorderPlacement
            | WindowStyleField::BorderEdges
            | WindowStyleField::BorderEffect => self.reset_border_field(field),
            WindowStyleField::GlowEnabled
            | WindowStyleField::GlowColor(_)
            | WindowStyleField::GlowPlacement(_)
            | WindowStyleField::GlowOpacity(_)
            | WindowStyleField::GlowBlur(_)
            | WindowStyleField::GlowSpread(_) => self.reset_glow_field(field, base),
            WindowStyleField::ShadowEnabled
            | WindowStyleField::ShadowColor(_)
            | WindowStyleField::ShadowOpacity(_)
            | WindowStyleField::ShadowBlur(_)
            | WindowStyleField::ShadowSpread(_)
            | WindowStyleField::ShadowOffsetX(_)
            | WindowStyleField::ShadowOffsetY(_) => self.reset_shadow_field(field),
        }
    }

    fn reset_border_field(&mut self, field: WindowStyleField) {
        let Some(border) = self.border.as_mut() else {
            return;
        };
        match field {
            WindowStyleField::BorderEnabled => border.enabled = None,
            WindowStyleField::BorderColor => border.color = None,
            WindowStyleField::BorderThickness => border.thickness = None,
            WindowStyleField::BorderOpacity => border.opacity = None,
            WindowStyleField::BorderPlacement => border.placement = None,
            WindowStyleField::BorderEdges => border.edges = None,
            WindowStyleField::BorderEffect => border.effect = None,
            _ => {}
        }
        if border.is_empty() {
            self.border = None;
        }
    }

    fn reset_glow_field(&mut self, field: WindowStyleField, base: Option<&WindowStateStyleConfig>) {
        let Some(glow) = self.glow.as_mut() else {
            return;
        };
        let fallbacks = base.map(|b| glow.resolved_layer_fallbacks(&b.glow));
        let is_inner_at = |idx: usize| match fallbacks.as_ref() {
            Some(f) => f
                .get(idx)
                .is_some_and(|l| l.placement == GlowPlacement::Inner),
            None => idx > 0,
        };
        match field {
            WindowStyleField::GlowEnabled => glow.enabled = None,
            WindowStyleField::GlowColor(idx) => {
                clear_glow_layer_field(glow, idx, is_inner_at(idx), |l| l.color = None);
            }
            WindowStyleField::GlowPlacement(idx) => {
                clear_glow_layer_field(glow, idx, is_inner_at(idx), |l| l.placement = None);
            }
            WindowStyleField::GlowOpacity(idx) => {
                clear_glow_layer_field(glow, idx, is_inner_at(idx), |l| l.opacity = None);
            }
            WindowStyleField::GlowBlur(idx) => {
                clear_glow_layer_field(glow, idx, is_inner_at(idx), |l| l.blur = None);
            }
            WindowStyleField::GlowSpread(idx) => {
                clear_glow_layer_field(glow, idx, is_inner_at(idx), |l| l.spread = None);
            }
            _ => {}
        }
        if glow.is_empty() {
            self.glow = None;
        }
    }

    fn reset_shadow_field(&mut self, field: WindowStyleField) {
        let Some(shadow) = self.shadow.as_mut() else {
            return;
        };
        match field {
            WindowStyleField::ShadowEnabled => shadow.enabled = None,
            WindowStyleField::ShadowColor(idx) => {
                clear_shadow_layer_field(shadow, idx, |l| l.color = None);
            }
            WindowStyleField::ShadowOpacity(idx) => {
                clear_shadow_layer_field(shadow, idx, |l| l.opacity = None);
            }
            WindowStyleField::ShadowBlur(idx) => {
                clear_shadow_layer_field(shadow, idx, |l| l.blur = None);
            }
            WindowStyleField::ShadowSpread(idx) => {
                clear_shadow_layer_field(shadow, idx, |l| l.spread = None);
            }
            WindowStyleField::ShadowOffsetX(idx) => {
                clear_shadow_layer_field(shadow, idx, |l| l.offset_x = None);
            }
            WindowStyleField::ShadowOffsetY(idx) => {
                clear_shadow_layer_field(shadow, idx, |l| l.offset_y = None);
            }
            _ => {}
        }
        if shadow.is_empty() {
            self.shadow = None;
        }
    }
}

fn clear_glow_layer_field(
    glow: &mut GlowStyleOverride,
    idx: usize,
    clear_inner: bool,
    clear: impl Fn(&mut GlowLayerOverride),
) {
    if idx == 0 && !clear_inner {
        prune_opt(&mut glow.outer, &clear, GlowLayerOverride::is_empty);
    }
    if clear_inner {
        prune_opt(&mut glow.inner, &clear, GlowLayerOverride::is_empty);
    }
    if let Some(layer) = glow.layers.get_mut(idx) {
        clear(layer);
    }
    while glow.layers.last().is_some_and(GlowLayerOverride::is_empty) {
        glow.layers.pop();
    }
}

fn clear_shadow_layer_field(
    shadow: &mut ShadowStyleOverride,
    idx: usize,
    clear: impl Fn(&mut ShadowLayerOverride),
) {
    if idx == 0 {
        clear(&mut shadow.primary);
    }
    if let Some(layer) = shadow.layers.get_mut(idx) {
        clear(layer);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowStylesOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at_rest: Option<WindowStateStyleOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focused: Option<WindowStateStyleOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dragging: Option<WindowStateStyleOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moving: Option<WindowStateStyleOverride>,
}

impl WindowStylesOverride {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.at_rest
            .as_ref()
            .is_none_or(WindowStateStyleOverride::is_empty)
            && self
                .focused
                .as_ref()
                .is_none_or(WindowStateStyleOverride::is_empty)
            && self
                .dragging
                .as_ref()
                .is_none_or(WindowStateStyleOverride::is_empty)
            && self
                .moving
                .as_ref()
                .is_none_or(WindowStateStyleOverride::is_empty)
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            at_rest: self
                .at_rest
                .map(|o| o.normalized(WindowStyleState::AtRest))
                .filter(|o| !o.is_empty()),
            focused: self
                .focused
                .map(|o| o.normalized(WindowStyleState::Focused))
                .filter(|o| !o.is_empty()),
            dragging: self
                .dragging
                .map(|o| o.normalized(WindowStyleState::Dragging))
                .filter(|o| !o.is_empty()),
            moving: self
                .moving
                .map(|o| o.normalized(WindowStyleState::Moving))
                .filter(|o| !o.is_empty()),
        }
    }

    #[must_use]
    pub fn for_state(&self, state: WindowStyleState) -> Option<&WindowStateStyleOverride> {
        match state {
            WindowStyleState::AtRest => self.at_rest.as_ref(),
            WindowStyleState::Focused => self.focused.as_ref(),
            WindowStyleState::Dragging => self.dragging.as_ref(),
            WindowStyleState::Moving => self.moving.as_ref(),
        }
    }

    pub fn for_state_mut(&mut self, state: WindowStyleState) -> &mut WindowStateStyleOverride {
        let slot = match state {
            WindowStyleState::AtRest => &mut self.at_rest,
            WindowStyleState::Focused => &mut self.focused,
            WindowStyleState::Dragging => &mut self.dragging,
            WindowStyleState::Moving => &mut self.moving,
        };
        slot.get_or_insert_with(WindowStateStyleOverride::default)
    }

    pub fn clear_state(&mut self, state: WindowStyleState) {
        match state {
            WindowStyleState::AtRest => self.at_rest = None,
            WindowStyleState::Focused => self.focused = None,
            WindowStyleState::Dragging => self.dragging = None,
            WindowStyleState::Moving => self.moving = None,
        }
    }

    pub fn prune_matching_defaults(&mut self, defaults: &super::WindowStyleDefaults) {
        prune_state_opt(
            &mut self.at_rest,
            WindowStyleState::AtRest,
            &defaults.at_rest,
        );
        prune_state_opt(
            &mut self.focused,
            WindowStyleState::Focused,
            &defaults.focused,
        );
        prune_state_opt(
            &mut self.dragging,
            WindowStyleState::Dragging,
            &defaults.dragging,
        );
        prune_state_opt(&mut self.moving, WindowStyleState::Moving, &defaults.moving);
    }

    pub fn merge_from(&mut self, other: &Self) {
        merge_state_opt(&mut self.at_rest, &other.at_rest);
        merge_state_opt(&mut self.focused, &other.focused);
        merge_state_opt(&mut self.dragging, &other.dragging);
        merge_state_opt(&mut self.moving, &other.moving);
    }
}

fn prune_state_opt(
    target: &mut Option<WindowStateStyleOverride>,
    state: WindowStyleState,
    base: &WindowStateStyleConfig,
) {
    if let Some(ov) = target.as_mut() {
        ov.prune_matching_defaults(state, base);
        if ov.is_empty() {
            *target = None;
        }
    }
}

fn merge_state_opt(
    target: &mut Option<WindowStateStyleOverride>,
    incoming: &Option<WindowStateStyleOverride>,
) {
    if let Some(ov) = incoming {
        target
            .get_or_insert_with(WindowStateStyleOverride::default)
            .merge_from(ov);
    }
}
