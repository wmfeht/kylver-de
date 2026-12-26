// SPDX-License-Identifier: MIT

use smithay::{
    reexports::wayland_server::{
        DisplayHandle, Resource, backend::ObjectId, protocol::wl_surface::WlSurface,
    },
    wayland::compositor::{Cacheable, SurfaceData, with_states},
};

pub type ChromaticityCoords = [[f32; 2]; 4];

pub const REC709_PRIMARIES: ChromaticityCoords = [
    [0.6400, 0.3300],
    [0.3000, 0.6000],
    [0.1500, 0.0600],
    [0.3127, 0.3290],
];

pub const DISPLAY_P3_PRIMARIES: ChromaticityCoords = [
    [0.6800, 0.3200],
    [0.2650, 0.6900],
    [0.1500, 0.0600],
    [0.3127, 0.3290],
];

pub const BT2020_PRIMARIES: ChromaticityCoords = [
    [0.7080, 0.2920],
    [0.1700, 0.7970],
    [0.1310, 0.0460],
    [0.3127, 0.3290],
];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SurfaceTransferFunction {
    #[default]
    SrgbPiecewise,
    CompoundPower24,
    Gamma22,
    Bt1886,
    Power(f32),
    ExtLinear,
    St2084Pq,
    Hlg,
}

impl SurfaceTransferFunction {
    #[must_use]
    pub const fn is_hdr(self) -> bool {
        matches!(self, Self::St2084Pq | Self::Hlg | Self::ExtLinear)
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SrgbPiecewise | Self::CompoundPower24 => "sRGB",
            Self::Gamma22 => "Gamma 2.2",
            Self::Bt1886 => "BT.1886",
            Self::Power(_) => "Power",
            Self::ExtLinear => "scRGB",
            Self::St2084Pq => "PQ",
            Self::Hlg => "HLG",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SurfacePrimaries {
    #[default]
    Rec709,
    Bt2020,
    DisplayP3,
    Custom(ChromaticityCoords),
}

impl SurfacePrimaries {
    #[must_use]
    pub const fn coordinates(self) -> ChromaticityCoords {
        match self {
            Self::Rec709 => REC709_PRIMARIES,
            Self::Bt2020 => BT2020_PRIMARIES,
            Self::DisplayP3 => DISPLAY_P3_PRIMARIES,
            Self::Custom(coords) => coords,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rec709 => "Rec.709",
            Self::Bt2020 => "BT.2020",
            Self::DisplayP3 => "Display-P3",
            Self::Custom(_) => "Custom",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SurfaceColorRenderIntent {
    #[default]
    Perceptual,
    Relative,
    RelativeBpc,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IccSurfaceMeta {
    pub digest: [u8; 32],
    pub is_lut3d: bool,
    pub rgb_to_bt2020: [[f32; 3]; 3],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceColorDescription {
    pub transfer: SurfaceTransferFunction,
    pub primaries: SurfacePrimaries,
    pub min_lum_nits: f32,
    pub max_lum_nits: f32,
    pub reference_lum_nits: f32,
    pub target_primaries: ChromaticityCoords,
    pub target_min_lum_nits: f32,
    pub target_max_lum_nits: f32,
    pub max_cll_nits: Option<u32>,
    pub max_fall_nits: Option<u32>,
    pub render_intent: SurfaceColorRenderIntent,
    pub is_windows_scrgb: bool,
    pub is_windows_bt2100: bool,
    pub has_named_primaries: bool,
    pub icc: Option<IccSurfaceMeta>,
}

impl Default for SurfaceColorDescription {
    fn default() -> Self {
        Self::default_sdr(false)
    }
}

impl SurfaceColorDescription {
    #[must_use]
    pub const fn default_sdr(compound_v2: bool) -> Self {
        Self {
            transfer: if compound_v2 {
                SurfaceTransferFunction::CompoundPower24
            } else {
                SurfaceTransferFunction::SrgbPiecewise
            },
            primaries: SurfacePrimaries::Rec709,
            min_lum_nits: 0.2,
            max_lum_nits: 80.0,
            reference_lum_nits: 80.0,
            target_primaries: REC709_PRIMARIES,
            target_min_lum_nits: 0.2,
            target_max_lum_nits: 80.0,
            max_cll_nits: None,
            max_fall_nits: None,
            render_intent: SurfaceColorRenderIntent::Perceptual,
            is_windows_scrgb: false,
            is_windows_bt2100: false,
            has_named_primaries: true,
            icc: None,
        }
    }

    #[must_use]
    pub fn output_hdr_pq(
        min_lum_nits: f32,
        effective_peak_nits: f32,
        max_fall_nits: Option<u32>,
        sdr_white_nits: f32,
        target_primaries: ChromaticityCoords,
    ) -> Self {
        let safe_min = min_lum_nits.max(0.0);
        let safe_peak = effective_peak_nits.max(safe_min + 10.0);
        let peak_u32 = safe_peak.round().clamp(1.0, 10_000.0) as u32;
        Self {
            transfer: SurfaceTransferFunction::St2084Pq,
            primaries: SurfacePrimaries::Bt2020,
            min_lum_nits: safe_min,
            max_lum_nits: safe_min + 10_000.0,
            reference_lum_nits: sdr_white_nits.max(safe_min + 1.0),
            target_primaries,
            target_min_lum_nits: safe_min,
            target_max_lum_nits: safe_peak,
            max_cll_nits: Some(peak_u32),
            max_fall_nits: max_fall_nits.map(|f| f.min(peak_u32)),
            render_intent: SurfaceColorRenderIntent::Perceptual,
            is_windows_scrgb: false,
            is_windows_bt2100: false,
            has_named_primaries: true,
            icc: None,
        }
    }

    #[must_use]
    pub const fn is_hdr(&self) -> bool {
        self.transfer.is_hdr()
    }

    #[must_use]
    pub fn declared_max_nits(&self) -> Option<u32> {
        if let Some(cll) = self.max_cll_nits {
            return Some(cll);
        }
        if self.target_max_lum_nits.is_finite() && self.target_max_lum_nits > 0.0 {
            Some(self.target_max_lum_nits.round().clamp(1.0, 10_000.0) as u32)
        } else {
            None
        }
    }

    #[must_use]
    pub fn source_gamut_hint(&self) -> ChromaticityCoords {
        let container = self.primaries.coordinates();
        if !is_valid_primaries_triangle(self.target_primaries) {
            return container;
        }
        if !is_valid_primaries_triangle(container) {
            return container;
        }
        if primaries_triangle_area(self.target_primaries) + 1e-4
            < primaries_triangle_area(container)
        {
            self.target_primaries
        } else {
            container
        }
    }

    #[must_use]
    pub const fn requires_hdr_shader_on_sdr_output(&self) -> bool {
        self.is_hdr()
            || self.icc.is_some()
            || !matches!(self.primaries, SurfacePrimaries::Rec709)
            || matches!(
                self.transfer,
                SurfaceTransferFunction::Gamma22
                    | SurfaceTransferFunction::Bt1886
                    | SurfaceTransferFunction::Power(_)
            )
    }

    #[must_use]
    pub fn quantized_key(&self) -> DescCacheKey {
        let (tf_tag, tf_param) = match self.transfer {
            SurfaceTransferFunction::SrgbPiecewise => (0, 0),
            SurfaceTransferFunction::CompoundPower24 => (1, 0),
            SurfaceTransferFunction::Gamma22 => (2, 0),
            SurfaceTransferFunction::Bt1886 => (3, 0),
            SurfaceTransferFunction::Power(exp) => (4, (f64::from(exp) * 10_000.0).round() as u32),
            SurfaceTransferFunction::ExtLinear => (5, 0),
            SurfaceTransferFunction::St2084Pq => (6, 0),
            SurfaceTransferFunction::Hlg => (7, 0),
        };
        let p_tag = match self.primaries {
            SurfacePrimaries::Rec709 => 0,
            SurfacePrimaries::Bt2020 => 1,
            SurfacePrimaries::DisplayP3 => 2,
            SurfacePrimaries::Custom(_) => 3,
        };
        let q_xy = |v: f32| (f64::from(v) * 1_000_000.0).round() as i32;
        DescCacheKey {
            tf_tag,
            tf_param,
            primaries_tag: p_tag,
            min_lum_10000: (f64::from(self.min_lum_nits.max(0.0)) * 10_000.0).round() as u32,
            target_min_lum_10000: (f64::from(self.target_min_lum_nits.max(0.0)) * 10_000.0).round()
                as u32,
            target_max_lum: self.target_max_lum_nits.max(0.0).round() as u32,
            reference_lum: self.reference_lum_nits.max(0.0).round() as u32,
            target_primaries_million: self.target_primaries.map(|[x, y]| [q_xy(x), q_xy(y)]),
            max_cll: self.max_cll_nits,
            max_fall: self.max_fall_nits,
            icc_digest: self.icc.map(|m| m.digest),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DescCacheKey {
    tf_tag: u8,
    tf_param: u32,
    primaries_tag: u8,
    min_lum_10000: u32,
    target_min_lum_10000: u32,
    target_max_lum: u32,
    reference_lum: u32,
    target_primaries_million: [[i32; 2]; 4],
    max_cll: Option<u32>,
    max_fall: Option<u32>,
    icc_digest: Option<[u8; 32]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SurfaceAlphaMode {
    #[default]
    PremultipliedElectrical,
    PremultipliedOptical,
    Straight,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SurfaceColorRange {
    #[default]
    Full,
    Limited,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SurfaceColorRepresentation {
    pub alpha_mode: SurfaceAlphaMode,
    pub range: SurfaceColorRange,
    pub chroma_location: Option<u32>,
}

impl SurfaceColorRepresentation {
    #[must_use]
    pub const fn requires_hdr_shader_on_sdr_output(self) -> bool {
        matches!(self.alpha_mode, SurfaceAlphaMode::PremultipliedOptical)
            || matches!(self.range, SurfaceColorRange::Limited)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColorManagementSurfaceCachedState {
    pub description: Option<SurfaceColorDescription>,
    pub dirty_seq: u64,
}

impl Cacheable for ColorManagementSurfaceCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        self.clone()
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColorRepresentationSurfaceCachedState {
    pub representation: SurfaceColorRepresentation,
    pub dirty_seq: u64,
}

impl Cacheable for ColorRepresentationSurfaceCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

#[must_use]
pub(crate) fn surface_color_description_from_states(
    states: &SurfaceData,
) -> Option<SurfaceColorDescription> {
    let mut guard = states
        .cached_state
        .get::<ColorManagementSurfaceCachedState>();
    guard.current().description
}

#[must_use]
pub(crate) fn surface_color_description(surface: &WlSurface) -> Option<SurfaceColorDescription> {
    with_states(surface, surface_color_description_from_states)
}

#[must_use]
pub(crate) fn surface_color_representation(surface: &WlSurface) -> SurfaceColorRepresentation {
    with_states(surface, |states| {
        let mut guard = states
            .cached_state
            .get::<ColorRepresentationSurfaceCachedState>();
        guard.current().representation
    })
}

#[must_use]
pub(crate) fn has_pending_color_state_dirty(states: &SurfaceData) -> bool {
    {
        let mut cm = states
            .cached_state
            .get::<ColorManagementSurfaceCachedState>();
        let cur_seq = cm.current().dirty_seq;
        if cm.pending().dirty_seq != cur_seq {
            return true;
        }
    }
    let mut cr = states
        .cached_state
        .get::<ColorRepresentationSurfaceCachedState>();
    let cur_seq = cr.current().dirty_seq;
    cr.pending().dirty_seq != cur_seq
}

pub(crate) fn primaries_triangle_area(coords: ChromaticityCoords) -> f32 {
    let [r, g, b, _w] = coords;
    0.5 * ((g[0] - r[0]) * (b[1] - r[1]) - (b[0] - r[0]) * (g[1] - r[1]))
}

pub(crate) fn is_valid_primaries_triangle(coords: ChromaticityCoords) -> bool {
    let all_in_bounds = coords.iter().all(|&[x, y]| {
        x.is_finite()
            && y.is_finite()
            && x > 0.0
            && y > 0.0
            && x < 1.0
            && y < 1.0
            && x + y <= 1.0001
    });
    all_in_bounds && primaries_triangle_area(coords) > 1e-4
}

#[must_use]
pub(super) fn xy_to_i32_million(coord: f32) -> i32 {
    (f64::from(coord) * 1_000_000.0).round() as i32
}

#[must_use]
pub(super) fn nits_to_u32_10000(nits: f32) -> u32 {
    (f64::from(nits.max(0.0)) * 10_000.0)
        .round()
        .clamp(0.0, f64::from(u32::MAX)) as u32
}

#[must_use]
pub(super) fn nits_to_u32(nits: f32) -> u32 {
    nits.max(0.0).round().clamp(0.0, f64::from(u32::MAX) as f32) as u32
}

#[must_use]
pub(super) const fn split_desc_id(id: u64) -> (u32, u32) {
    ((id >> 32) as u32, (id & 0xFFFF_FFFF) as u32)
}

#[must_use]
pub(super) const fn desc_id_v1(id: u64) -> u32 {
    let lo = (id & 0xFFFF_FFFF) as u32;
    if lo == 0 { 1 } else { lo }
}

#[must_use]
pub(super) fn surface_object_id(surface: &WlSurface) -> ObjectId {
    surface.id()
}
