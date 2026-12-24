// SPDX-License-Identifier: MIT

//! Wayland `wp_color_manager_v1` (v1–v3), RGB-only `wp_color_representation_manager_v1`, and
//! server-only `frog_color_management_factory_v1` protocol server state.
//!
//! Imports `wp_color_manager_v1` and `wp_color_representation_manager_v1` directly from Smithay's
//! re-exported `wayland_protocols` server modules (zero `Cargo.toml` edits, zero new `unsafe`).

mod frog;
mod image_desc;
mod manager;
mod representation;
mod types;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_icc;
#[cfg(test)]
mod tests_icc_popup;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kylver_core::OutputId;
use kylver_core::hdr::icc::CompiledIccProfile;
use kylver_protocol::wayland::frog_color_management::frog_color_managed_surface::FrogColorManagedSurface;
use smithay::{
    output::{Output, WeakOutput},
    reexports::{
        wayland_protocols::wp::{
            color_management::v1::server::{
                wp_color_management_output_v1::WpColorManagementOutputV1,
                wp_color_management_surface_feedback_v1::WpColorManagementSurfaceFeedbackV1,
                wp_color_management_surface_v1::WpColorManagementSurfaceV1,
                wp_color_manager_v1::WpColorManagerV1,
                wp_image_description_info_v1::WpImageDescriptionInfoV1,
            },
            color_representation::v1::server::{
                wp_color_representation_manager_v1::WpColorRepresentationManagerV1,
                wp_color_representation_surface_v1::WpColorRepresentationSurfaceV1,
            },
        },
        wayland_server::{
            DisplayHandle, Resource, backend::ObjectId, protocol::wl_surface::WlSurface,
        },
    },
    wayland::compositor::{SurfaceAttributes, with_states},
};

use crate::state::KylverState;

pub use frog::FrogSurfaceData;
pub use image_desc::{IccCreatorData, ImageDescCreatorData, ImageDescData, ImageDescState};
pub use manager::{ColorFeedbackData, ColorOutputData, ColorSurfaceData};
pub use representation::ColorReprSurfaceData;
pub use types::{
    BT2020_PRIMARIES, ChromaticityCoords, ColorManagementSurfaceCachedState,
    ColorRepresentationSurfaceCachedState, DISPLAY_P3_PRIMARIES, IccSurfaceMeta, REC709_PRIMARIES,
    SurfaceAlphaMode, SurfaceColorDescription, SurfaceColorRange, SurfaceColorRenderIntent,
    SurfaceColorRepresentation, SurfacePrimaries, SurfaceTransferFunction,
};
pub(crate) use types::{
    has_pending_color_state_dirty, is_valid_primaries_triangle, surface_color_description,
    surface_color_description_from_states, surface_color_representation,
};

/// Registers `wp_color_manager_v1` (v3), `wp_color_representation_manager_v1` (v1), and
/// `frog_color_management_factory_v1` (v1) globals on `display_handle`.
pub fn register_color_management_globals(display_handle: &DisplayHandle) {
    use kylver_protocol::wayland::frog_color_management::frog_color_management_factory_v1::FrogColorManagementFactoryV1;
    let _ = display_handle.create_global::<KylverState, WpColorManagerV1, ()>(3, ());
    let _ = display_handle.create_global::<KylverState, WpColorRepresentationManagerV1, ()>(1, ());
    let _ = display_handle.create_global::<KylverState, FrogColorManagementFactoryV1, ()>(1, ());
}

#[derive(Debug)]
struct ColorOutputRecord {
    output_id: Option<OutputId>,
    weak_output: Option<WeakOutput>,
    resource: WpColorManagementOutputV1,
    inert: bool,
}

#[derive(Debug)]
struct ColorSurfaceRecord {
    resource: WpColorManagementSurfaceV1,
    inert: bool,
}

#[derive(Debug)]
struct ColorFeedbackRecord {
    surface: WlSurface,
    surface_id: ObjectId,
    resource: WpColorManagementSurfaceFeedbackV1,
    inert: bool,
    last_preferred_id: Option<u64>,
}

#[derive(Debug)]
struct ReprSurfaceRecord {
    resource: WpColorRepresentationSurfaceV1,
    inert: bool,
}

#[derive(Debug)]
struct FrogSurfaceRecord {
    surface: WlSurface,
    resource: FrogColorManagedSurface,
    inert: bool,
    pending_transfer: Option<SurfaceTransferFunction>,
    pending_primaries: Option<SurfacePrimaries>,
    pending_min_lum: f32,
    pending_max_lum: f32,
    pending_target_primaries: Option<ChromaticityCoords>,
    pending_max_cll: Option<u32>,
    pending_max_fall: Option<u32>,
    pending_render_intent: SurfaceColorRenderIntent,
    last_metadata: Option<[u32; 12]>,
}

use types::DescCacheKey;

const MAX_CACHED_CPU_ICC_PROFILES: usize = 64;

/// Compositor-side state backing `wp_color_management_v1`, `wp_color_representation_v1`, and
/// `frog_color_management_v1`.
#[derive(Debug)]
pub struct ColorManagementState {
    next_record_id: u64,
    next_image_desc_id: u64,
    next_surface_rev: u64,
    desc_id_cache: HashMap<DescCacheKey, u64>,
    outputs: HashMap<u64, ColorOutputRecord>,
    edid_primaries_by_output: HashMap<OutputId, ChromaticityCoords>,
    measured_primaries_by_output: HashMap<OutputId, ChromaticityCoords>,
    surfaces_by_wl: HashMap<ObjectId, ColorSurfaceRecord>,
    feedbacks: HashMap<u64, ColorFeedbackRecord>,
    repr_by_wl: HashMap<ObjectId, ReprSurfaceRecord>,
    frog_by_wl: HashMap<ObjectId, FrogSurfaceRecord>,
    icc_profiles: HashMap<[u8; 32], (Arc<CompiledIccProfile>, AtomicU64)>,
    icc_tick: AtomicU64,
    /// Destructor `wp_image_description_info_v1::done` events deferred until after
    /// `Display::dispatch_clients` returns (`wayland-backend 0.3.17` panics if a `type="destructor"`
    /// event destroys a `new_id` child inside the `Dispatch::request` that created it).
    pending_info_done: Vec<WpImageDescriptionInfoV1>,
}

impl Default for ColorManagementState {
    fn default() -> Self {
        Self::new()
    }
}

impl ColorManagementState {
    /// Creates an empty [`ColorManagementState`] with monotonic non-zero image description IDs.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_record_id: 1,
            next_image_desc_id: 1,
            next_surface_rev: 1,
            desc_id_cache: HashMap::new(),
            outputs: HashMap::new(),
            edid_primaries_by_output: HashMap::new(),
            measured_primaries_by_output: HashMap::new(),
            surfaces_by_wl: HashMap::new(),
            feedbacks: HashMap::new(),
            repr_by_wl: HashMap::new(),
            frog_by_wl: HashMap::new(),
            icc_profiles: HashMap::new(),
            icc_tick: AtomicU64::new(0),
            pending_info_done: Vec::new(),
        }
    }

    /// Emits queued `wp_image_description_info_v1::done` destructor events after
    /// `Display::dispatch_clients` completes so `wayland-backend 0.3.17` finishes registering
    /// child user data before destruction.
    pub fn flush_pending_info_done(&mut self) {
        for info in self.pending_info_done.drain(..) {
            if info.is_alive() {
                info.done();
            }
        }
    }

    pub(super) fn alloc_record_id(&mut self) -> u64 {
        let id = self.next_record_id;
        self.next_record_id = id.wrapping_add(1).max(1);
        id
    }

    /// Allocates a fresh non-zero monotonic 64-bit image description ID (never recycled).
    pub(super) fn alloc_desc_id(&mut self) -> u64 {
        let id = self.next_image_desc_id.max(1);
        self.next_image_desc_id = id.wrapping_add(1).max(1);
        id
    }

    /// Returns a stable monotonic ID for `desc` (reusing cached IDs for identical descriptions).
    pub(super) fn intern_desc_id(&mut self, desc: &SurfaceColorDescription) -> u64 {
        let key = desc.quantized_key();
        if let Some(&existing) = self.desc_id_cache.get(&key) {
            return existing;
        }
        let id = self.alloc_desc_id();
        self.desc_id_cache.insert(key, id);
        id
    }

    pub(super) fn next_surface_rev(&mut self) -> u64 {
        let rev = self.next_surface_rev;
        self.next_surface_rev = rev.wrapping_add(1).max(1);
        rev
    }

    fn next_icc_tick(&self) -> u64 {
        self.icc_tick
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }

    pub(super) fn store_icc_profile(&mut self, profile: Arc<CompiledIccProfile>) {
        let digest = profile.digest();
        let tick = self.next_icc_tick();
        if let Some(entry) = self.icc_profiles.get(&digest) {
            entry.1.store(tick, Ordering::Relaxed);
            return;
        }
        if self.icc_profiles.len() >= MAX_CACHED_CPU_ICC_PROFILES
            && let Some((&victim, _)) = self
                .icc_profiles
                .iter()
                .min_by_key(|(_, (_, entry_tick))| entry_tick.load(Ordering::Relaxed))
        {
            self.icc_profiles.remove(&victim);
        }
        self.icc_profiles
            .insert(digest, (profile, AtomicU64::new(tick)));
    }

    #[must_use]
    pub(crate) fn has_icc_profiles(&self) -> bool {
        !self.icc_profiles.is_empty()
    }

    #[must_use]
    pub(crate) fn icc_profile_ref(&self, digest: [u8; 32]) -> Option<Arc<CompiledIccProfile>> {
        let (profile, entry_tick) = self.icc_profiles.get(&digest)?;
        entry_tick.store(self.next_icc_tick(), Ordering::Relaxed);
        Some(Arc::clone(profile))
    }

    /// Marks all `wp_color_management_output_v1` objects bound to `output_id` permanently inert
    /// (called on disable, mirror, rename, or removal so re-enabled outputs never rebind them).
    pub fn mark_output_inert(&mut self, output_id: OutputId) {
        for record in self.outputs.values_mut() {
            if record.output_id == Some(output_id) {
                record.inert = true;
            }
        }
    }

    pub fn set_output_edid_primaries(
        &mut self,
        output_id: OutputId,
        chrom: Option<crate::edid::EdidChromaticity>,
    ) {
        update_primaries_entry(
            &mut self.edid_primaries_by_output,
            output_id,
            chrom.map(edid_chromaticity_to_coords),
        );
    }

    pub fn set_output_measured_primaries(
        &mut self,
        output_id: OutputId,
        primaries: Option<ChromaticityCoords>,
    ) {
        update_primaries_entry(&mut self.measured_primaries_by_output, output_id, primaries);
    }

    pub fn clear_output_primaries(&mut self, output_id: OutputId) {
        self.edid_primaries_by_output.remove(&output_id);
        self.measured_primaries_by_output.remove(&output_id);
    }

    #[must_use]
    pub fn output_edid_primaries(&self, output_id: OutputId) -> Option<ChromaticityCoords> {
        self.edid_primaries_by_output
            .get(&output_id)
            .copied()
            .filter(|&c| is_valid_primaries_triangle(c))
    }

    #[must_use]
    pub fn output_measured_primaries(&self, output_id: OutputId) -> Option<ChromaticityCoords> {
        self.measured_primaries_by_output
            .get(&output_id)
            .copied()
            .filter(|&c| is_valid_primaries_triangle(c))
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn first_frog_surface_description(&self) -> Option<SurfaceColorDescription> {
        self.frog_by_wl
            .values()
            .next()
            .and_then(|rec| surface_color_description(&rec.surface))
    }

    /// Marks all color-management, feedback, representation, and frog extensions targeting
    /// `surface_id` inert after the backing `wl_surface` is destroyed.
    pub fn on_surface_destroyed(&mut self, surface_id: &ObjectId) {
        if let Some(rec) = self.surfaces_by_wl.get_mut(surface_id) {
            rec.inert = true;
        }
        if let Some(rec) = self.repr_by_wl.get_mut(surface_id) {
            rec.inert = true;
        }
        if let Some(rec) = self.frog_by_wl.get_mut(surface_id) {
            rec.inert = true;
        }
        for fb in self.feedbacks.values_mut() {
            if &fb.surface_id == surface_id {
                fb.inert = true;
            }
        }
    }

    /// Validates RGB-only `wp_color_representation_surface_v1` constraints on `wl_surface::commit`.
    ///
    /// Because Kylver is RGB-only in v1, any committed buffer paired with a `chroma_location`
    /// (`type_0..=type_5`) raises `wp_color_representation_surface_v1::error::pixel_format`.
    pub fn validate_committed_representation(&self, surface: &WlSurface) {
        let Some(rec) = self.repr_by_wl.get(&surface.id()) else {
            return;
        };
        if rec.inert || !rec.resource.is_alive() {
            return;
        }
        let chroma = with_states(surface, |states| {
            let mut cr = states
                .cached_state
                .get::<ColorRepresentationSurfaceCachedState>();
            let cur_chroma = cr.current().representation.chroma_location;
            let has_buffer = states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .buffer
                .is_some();
            cur_chroma.filter(|_| has_buffer)
        });
        if chroma.is_some() {
            use smithay::reexports::wayland_protocols::wp::color_representation::v1::server::wp_color_representation_surface_v1::Error as ReprError;
            rec.resource.post_error(
                ReprError::PixelFormat,
                "chroma_location is incompatible with RGB buffers",
            );
        }
    }
}

impl KylverState {
    /// Builds the active output's `SurfaceColorDescription` for `wp_color_management_output_v1`
    /// (respecting bound protocol version for `srgb` vs `compound_power_2_4`).
    #[must_use]
    pub fn output_color_description(
        &self,
        output_id: OutputId,
        version: u32,
        target_peak_override: Option<f32>,
    ) -> SurfaceColorDescription {
        let Some(managed) = self.outputs.get(output_id) else {
            return SurfaceColorDescription::default_sdr(version >= 2);
        };
        let serial =
            (!managed.info.serial.trim().is_empty()).then_some(managed.info.serial.as_str());
        let output_cfg = self.hdr_store.output_config_for(&managed.info.name, serial);
        let calibration_enabled = output_cfg.is_some_and(|c| c.calibration_enabled);
        let edid = edid_calibration_from_summary(&managed.info);
        let cal = self
            .hdr_store
            .effective_calibration(&managed.info.name, serial, edid);
        let use_edid = cal.hdr_metadata_mode == kylver_tokens::hdr::HdrMetadataMode::AutoEdid;
        let measured = self.color_management.output_measured_primaries(output_id);
        let edid_prim = self.color_management.output_edid_primaries(output_id);

        if !managed.info.hdr_enabled {
            let mut desc = SurfaceColorDescription::default_sdr(version >= 2);
            desc.target_primaries = resolve_output_target_primaries(OutputPrimariesInput {
                measured,
                edid: edid_prim,
                calibration_enabled,
                use_edid,
                fallback: REC709_PRIMARIES,
            });
            if calibration_enabled && let Some(cfg) = output_cfg {
                apply_sdr_calibration_bounds(&mut desc, cfg);
            }
            return desc;
        }
        let peak = target_peak_override.map_or(cal.effective_peak_nits, |ov| {
            ov.max(cal.min_luminance_nits + 10.0)
        });
        let max_fall = Some(cal.max_frame_avg_luminance_nits.round().max(1.0) as u32);
        let target_primaries = resolve_output_target_primaries(OutputPrimariesInput {
            measured,
            edid: edid_prim,
            calibration_enabled,
            use_edid,
            fallback: BT2020_PRIMARIES,
        });
        SurfaceColorDescription::output_hdr_pq(
            cal.min_luminance_nits,
            peak,
            max_fall,
            cal.desktop_sdr_white_nits,
            target_primaries,
        )
    }

    /// Emits `wp_color_management_output_v1::image_description_changed` (followed by
    /// `if wl_output.version() >= 2 { wl_output.done(); }`) and refreshes surface feedback for
    /// `output_id`.
    pub fn notify_color_management_output_changed(&mut self, output_id: OutputId) {
        let Some(live_output) = self
            .outputs
            .get(output_id)
            .filter(|m| m.global.is_some() && m.is_independent())
            .map(|m| m.wl_output.clone())
        else {
            self.color_management.mark_output_inert(output_id);
            return;
        };

        let mut sent_done_for: HashSet<ObjectId> = HashSet::new();
        for rec in self.color_management.outputs.values() {
            if rec.inert || rec.output_id != Some(output_id) || !rec.resource.is_alive() {
                continue;
            }
            let Some(upgraded) = rec.weak_output.as_ref().and_then(WeakOutput::upgrade) else {
                continue;
            };
            if upgraded != live_output {
                continue;
            }
            rec.resource.image_description_changed();
            if let Some(client) = rec.resource.client() {
                send_wl_output_done_v2(&live_output, &client, &mut sent_done_for);
            }
        }

        // Also update feedback and frog preferred metadata for surfaces on this output.
        let fb_surfaces: Vec<WlSurface> = self
            .color_management
            .feedbacks
            .values()
            .filter(|fb| !fb.inert && fb.resource.is_alive())
            .map(|fb| fb.surface.clone())
            .collect();
        for surface in fb_surfaces {
            self.notify_surface_color_feedback_changed(&surface);
        }
        let frog_surfaces: Vec<WlSurface> = self
            .color_management
            .frog_by_wl
            .values()
            .filter(|fr| !fr.inert && fr.resource.is_alive())
            .map(|fr| fr.surface.clone())
            .collect();
        for surface in frog_surfaces {
            self.notify_frog_preferred_metadata(&surface);
        }
    }

    /// Recomputes preferred image description for `surface` and emits `preferred_changed` (v1) or
    /// `preferred_changed2` (v2+) on any attached feedback resources, preserving per-version
    /// SDR transfer-function ID consistency (`SrgbPiecewise` on v1, `CompoundPower24` on v2+).
    pub fn notify_surface_color_feedback_changed(&mut self, surface: &WlSurface) {
        let surface_id = surface.id();
        let desc_v1 = self.preferred_description_for_surface(surface, 1);
        let desc_v2 = self.preferred_description_for_surface(surface, 2);
        let desc_id_v1 = self.color_management.intern_desc_id(&desc_v1);
        let desc_id_v2 = self.color_management.intern_desc_id(&desc_v2);
        for fb in self.color_management.feedbacks.values_mut() {
            if fb.inert || fb.surface_id != surface_id || !fb.resource.is_alive() {
                continue;
            }
            let target_id = if fb.resource.version() >= 2 {
                desc_id_v2
            } else {
                desc_id_v1
            };
            if fb.last_preferred_id == Some(target_id) {
                continue;
            }
            fb.last_preferred_id = Some(target_id);
            if fb.resource.version() >= 2 {
                let (hi, lo) = types::split_desc_id(target_id);
                fb.resource.preferred_changed2(hi, lo);
            } else {
                fb.resource.preferred_changed(types::desc_id_v1(target_id));
            }
        }
    }

    /// Emits updated `frog_color_managed_surface::preferred_metadata` if output metadata changed.
    pub fn notify_frog_preferred_metadata(&mut self, surface: &WlSurface) {
        let surface_id = surface.id();
        let desc = self.preferred_description_for_surface(surface, 2);
        let packed = frog::pack_frog_metadata(&desc);
        if let Some(rec) = self.color_management.frog_by_wl.get_mut(&surface_id)
            && !rec.inert
            && rec.resource.is_alive()
            && rec.last_metadata != Some(packed)
        {
            rec.last_metadata = Some(packed);
            frog::emit_frog_metadata(&rec.resource, packed);
        }
    }

    /// Resolves the preferred image description for `surface` (active output modulated by any
    /// per-window `target_peak_nits` override).
    #[must_use]
    pub fn preferred_description_for_surface(
        &self,
        surface: &WlSurface,
        version: u32,
    ) -> SurfaceColorDescription {
        let win_id = self.window_id_for_surface(surface);
        let output_id = win_id
            .and_then(|wid| self.core.output_for_window(wid))
            .or_else(|| self.focused_output().map(|m| m.id))
            .or_else(|| self.primary_output().map(|m| m.id));
        let Some(out_id) = output_id else {
            return SurfaceColorDescription::default_sdr(version >= 2);
        };
        let target_peak_override = win_id.and_then(|wid| {
            self.resolve_window_hdr_on_output(wid, out_id)
                .and_then(|res| res.resolved.hdr.target_peak_nits.as_option())
        });
        self.output_color_description(out_id, version, target_peak_override)
    }
}

fn send_wl_output_done_v2(
    output: &Output,
    client: &smithay::reexports::wayland_server::Client,
    sent_done_for: &mut HashSet<ObjectId>,
) {
    for wl_out in output.client_outputs(client) {
        if wl_out.version() >= 2 && sent_done_for.insert(wl_out.id()) {
            wl_out.done();
        }
    }
}

fn update_primaries_entry(
    map: &mut HashMap<OutputId, ChromaticityCoords>,
    output_id: OutputId,
    primaries: Option<ChromaticityCoords>,
) {
    match primaries.filter(|&c| is_valid_primaries_triangle(c)) {
        Some(valid) => {
            map.insert(output_id, valid);
        }
        None => {
            map.remove(&output_id);
        }
    }
}

struct OutputPrimariesInput {
    measured: Option<ChromaticityCoords>,
    edid: Option<ChromaticityCoords>,
    calibration_enabled: bool,
    use_edid: bool,
    fallback: ChromaticityCoords,
}

fn resolve_output_target_primaries(input: OutputPrimariesInput) -> ChromaticityCoords {
    if input.calibration_enabled
        && let Some(m) = input.measured.filter(|&c| is_valid_primaries_triangle(c))
    {
        return m;
    }
    if input.use_edid
        && let Some(e) = input.edid.filter(|&c| is_valid_primaries_triangle(c))
    {
        return e;
    }
    input.fallback
}

fn apply_sdr_calibration_bounds(
    desc: &mut SurfaceColorDescription,
    cfg: &kylver_tokens::hdr::OutputHdrConfig,
) {
    if let Some(min_nits) = cfg
        .calibration_min_nits
        .as_option()
        .filter(|v| v.is_finite() && *v >= 0.0)
    {
        desc.target_min_lum_nits = min_nits;
    }
    if let Some(max_nits) = cfg
        .calibration_peak_nits
        .as_option()
        .filter(|v| v.is_finite() && *v > desc.target_min_lum_nits)
    {
        desc.target_max_lum_nits = max_nits;
    }
}

#[must_use]
pub fn edid_chromaticity_to_coords(chrom: crate::edid::EdidChromaticity) -> ChromaticityCoords {
    let xy = |c: crate::edid::EdidCieXy10| {
        let (x, y) = c.to_f32();
        [x, y]
    };
    [
        xy(chrom.red),
        xy(chrom.green),
        xy(chrom.blue),
        xy(chrom.white),
    ]
}

/// Converts integer fixed-point EDID fields on [`kylver_protocol::ipc::OutputSummary`] into
/// [`kylver_core::hdr::OutputEdidCalibration`].
#[must_use]
pub(crate) fn edid_calibration_from_summary(
    info: &kylver_protocol::ipc::OutputSummary,
) -> kylver_core::hdr::OutputEdidCalibration {
    kylver_core::hdr::OutputEdidCalibration {
        max_luminance_nits: info.edid_max_luminance_nits.map(|v| v as f32),
        max_frame_avg_luminance_nits: info.edid_max_fall_nits.map(|v| v as f32),
        min_luminance_nits: info
            .edid_min_luminance_10000th_nits
            .map(|v| v as f32 / 10_000.0),
    }
}
