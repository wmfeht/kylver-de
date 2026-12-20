// SPDX-License-Identifier: MIT

//! Hardware DRM/KMS CRTC Color Transformation Matrix (CTM) offload for Night Light.
//!
//! Linux DRM/KMS CRTCs expose an optional `"CTM"` blob property accepting a 3×3 RGB color
//! conversion matrix (`struct drm_color_ctm { __u64 matrix[9]; }`) encoded in **S31.32
//! sign-magnitude** fixed-point format. Offloading color-temperature / Night Light transforms to
//! CRTC hardware keeps zero-copy fullscreen Direct Scanout active (`0` GPU compositing passes)
//! while Night Light is enabled.
//!
//! This module is 100% safe Rust (zero `unsafe`).

use anyhow::{Context, bail};
use smithay::reexports::drm::control::{Device as ControlDevice, crtc, property};
use tracing::{debug, warn};

/// Neutral D65 daylight color temperature in Kelvin (`6500 K`), corresponding to the exact
/// identity [`ColorTransformMatrix::IDENTITY`].
pub const NEUTRAL_TEMPERATURE_K: u32 = 6500;

/// Minimum supported color temperature in Kelvin (`1500 K`, deep candlelight).
pub const MIN_TEMPERATURE_K: u32 = 1500;

/// Maximum supported color temperature in Kelvin (`10000 K`, cool overcast sky).
pub const MAX_TEMPERATURE_K: u32 = 10_000;

/// Exact byte size of Linux KMS `struct drm_color_ctm { __u64 matrix[9]; }`.
pub const DRM_CTM_BLOB_BYTE_LEN: usize = 72;

/// Sign bit (bit 63) in Linux DRM S31.32 sign-magnitude fixed-point encoding.
const DRM_S31_32_SIGN_BIT: u64 = 1_u64 << 63;

/// Maximum representable unsigned magnitude (`2^63 - 1`) in Linux DRM S31.32 fixed-point encoding.
const DRM_S31_32_MAX_MAGNITUDE: u64 = DRM_S31_32_SIGN_BIT - 1;

/// Fixed-point fractional scale (`2^32`, exact in IEEE 754 `f64`).
const DRM_S31_32_FRAC_SCALE: f64 = 4_294_967_296.0;

/// Exact IEEE 754 `f64` value of `2^63` used to clamp rounded magnitudes before integer conversion.
const TWO_POW_63_F64: f64 = 9_223_372_036_854_775_808.0;

/// Tolerance used by [`ColorTransformMatrix::is_identity`] (~4× S31.32 LSB `2^-32 ≈ 2.33e-10`).
const IDENTITY_EPSILON: f64 = 1e-9;

/// Row-major 3×3 RGB color transformation matrix for Linux DRM CRTC `CTM` hardware offload.
///
/// The matrix maps linear input RGB to output RGB according to the Linux KMS UAPI convention:
///
/// ```text
/// | R_out |   | m[0]  m[1]  m[2] |   | R_in |
/// | G_out | = | m[3]  m[4]  m[5] | * | G_in |
/// | B_out |   | m[6]  m[7]  m[8] |   | B_in |
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorTransformMatrix {
    /// Row-major 3×3 matrix entries `[r_r, r_g, r_b, g_r, g_g, g_b, b_r, b_g, b_b]`.
    pub matrix: [f64; 9],
}

impl Default for ColorTransformMatrix {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl ColorTransformMatrix {
    /// Exact 3×3 identity matrix (no color modification).
    pub const IDENTITY: Self = Self {
        matrix: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
    };

    /// Constructs a diagonal color transformation matrix applying per-channel RGB gains.
    #[must_use]
    pub const fn from_rgb_gains(r: f64, g: f64, b: f64) -> Self {
        Self {
            matrix: [r, 0.0, 0.0, 0.0, g, 0.0, 0.0, 0.0, b],
        }
    }

    /// Computes a diagonal RGB color-temperature matrix for `kelvin` using Tanner Helland's
    /// blackbody RGB approximation normalized to neutral white at [`NEUTRAL_TEMPERATURE_K`]
    /// (`6500 K`).
    ///
    /// - Inputs outside [`MIN_TEMPERATURE_K`]..=[`MAX_TEMPERATURE_K`] are clamped cleanly.
    /// - `from_kelvin(6500)` returns exact [`Self::IDENTITY`].
    /// - Warmer temperatures (`< 6500 K`) preserve full red (`1.0`) and smoothly attenuate green
    ///   and blue without ever clipping any gain above `1.0`.
    /// - Cooler temperatures (`> 6500 K`) normalize against the maximum relative channel so all
    ///   gains remain strictly bounded within `[0.0, 1.0]`.
    #[must_use]
    pub fn from_kelvin(kelvin: u32) -> Self {
        let clamped = kelvin.clamp(MIN_TEMPERATURE_K, MAX_TEMPERATURE_K);
        if clamped == NEUTRAL_TEMPERATURE_K {
            return Self::IDENTITY;
        }

        let (r_raw, g_raw, b_raw) = blackbody_rgb_255(clamped);
        let (r_ref, g_ref, b_ref) = blackbody_rgb_255(NEUTRAL_TEMPERATURE_K);

        let mut r = r_raw / r_ref;
        let mut g = g_raw / g_ref;
        let mut b = b_raw / b_ref;

        let max_gain = r.max(g).max(b);
        if max_gain > 1.0 {
            r /= max_gain;
            g /= max_gain;
            b /= max_gain;
        }

        Self::from_rgb_gains(r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0))
    }

    /// Returns `true` if every entry matches [`Self::IDENTITY`] within fixed-point precision
    /// (`1e-9`). Returns `false` if any entry is `NaN` or non-finite.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.matrix
            .iter()
            .zip(Self::IDENTITY.matrix.iter())
            .all(|(val, id)| (val - id).abs() <= IDENTITY_EPSILON)
    }

    /// Encodes all 9 matrix entries as Linux DRM S31.32 sign-magnitude `u64` words.
    #[must_use]
    pub fn to_drm_ctm_words(&self) -> [u64; 9] {
        self.matrix.map(encode_drm_s31_32)
    }

    /// Serializes this matrix into the exact 72-byte little-endian payload expected by Linux KMS
    /// `DRM_IOCTL_MODE_CREATEPROPBLOB` (`struct drm_color_ctm { __u64 matrix[9]; }`).
    #[must_use]
    pub fn to_drm_ctm_blob(&self) -> [u8; DRM_CTM_BLOB_BYTE_LEN] {
        drm_ctm_words_to_blob(self.to_drm_ctm_words())
    }

    /// Converts this 3×3 matrix into row-major `f32` entries for GPU shader CTM fallback
    /// (`kylver_gpu::SceneFrame::color_matrix` / `OutputRenderTargetSpec::color_matrix`).
    #[must_use]
    pub fn to_f32_array(&self) -> [f32; 9] {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "GPU shader CTM uniforms intentionally narrow f64 matrix gains to f32"
        )]
        self.matrix.map(|v| v as f32)
    }
}

/// Serializes 9 encoded Linux DRM S31.32 words into the 72-byte little-endian kernel blob payload.
fn drm_ctm_words_to_blob(words: [u64; 9]) -> [u8; DRM_CTM_BLOB_BYTE_LEN] {
    let mut blob = [0_u8; DRM_CTM_BLOB_BYTE_LEN];
    for (idx, word) in words.into_iter().enumerate() {
        let offset = idx * 8;
        blob[offset..offset + 8].copy_from_slice(&word.to_le_bytes());
    }
    blob
}

/// Tanner Helland's empirical blackbody RGB approximation returning unnormalized `[0.0, 255.0]`
/// channels for a clamped color temperature in Kelvin.
fn blackbody_rgb_255(kelvin: u32) -> (f64, f64, f64) {
    let temp = f64::from(kelvin) / 100.0;

    let red = if temp <= 66.0 {
        255.0
    } else {
        329.698_727_446 * (temp - 60.0).powf(-0.133_204_759_2)
    };

    let green = if temp <= 66.0 {
        99.470_802_586_1 * temp.ln() - 161.119_568_166_1
    } else {
        288.122_169_528_3 * (temp - 60.0).powf(-0.075_514_849_2)
    };

    let blue = if temp >= 66.0 {
        255.0
    } else if temp <= 19.0 {
        0.0
    } else {
        138.517_731_223_1 * (temp - 10.0).ln() - 305.044_792_730_7
    };

    (
        red.clamp(0.0, 255.0),
        green.clamp(0.0, 255.0),
        blue.clamp(0.0, 255.0),
    )
}

/// Encodes an `f64` into Linux KMS DRM `drm_color_ctm` **S31.32 sign-magnitude** fixed-point
/// format.
///
/// # Format Details
/// Linux DRM `CTM` uses **sign-magnitude** encoding, **not** two's complement:
/// - Bit 63 (`1 << 63`): sign bit (`1` for negative, `0` for non-negative).
/// - Bits `62..0`: unsigned magnitude `round(|value| * 2^32)` clamped to `(1 << 63) - 1`.
///
/// For example, `-1.0` encodes as `(1u64 << 63) | (1u64 << 32)` (`0x8000_0001_0000_0000`).
///
/// # Edge Cases
/// - `NaN`, `+0.0`, `-0.0`, and values whose magnitude rounds to `0` encode as `0` (never negative
///   zero).
/// - `+Inf` / `-Inf` and out-of-range finite magnitudes clamp safely to `(1 << 63) - 1` with the
///   appropriate sign bit.
#[must_use]
pub fn encode_drm_s31_32(value: f64) -> u64 {
    if value.is_nan() || value == 0.0 {
        return 0;
    }

    let negative = value.is_sign_negative();
    let magnitude = if value.is_infinite() {
        DRM_S31_32_MAX_MAGNITUDE
    } else {
        let scaled = (value.abs() * DRM_S31_32_FRAC_SCALE).round();
        if scaled >= TWO_POW_63_F64 {
            DRM_S31_32_MAX_MAGNITUDE
        } else {
            // SAFETY-EQUIVALENT INVARIANT: `scaled` is finite, non-negative, and strictly less
            // than `2^63`, so converting to `u64` is exact and strictly `<= DRM_S31_32_MAX_MAGNITUDE`.
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "scaled is finite, non-negative, rounded, and strictly < 2^63"
            )]
            let mag = scaled as u64;
            mag
        }
    };

    if magnitude == 0 {
        0
    } else if negative {
        DRM_S31_32_SIGN_BIT | magnitude
    } else {
        magnitude
    }
}

/// Decodes a Linux KMS DRM S31.32 sign-magnitude fixed-point `u64` back into `f64`.
#[must_use]
pub fn decode_drm_s31_32(raw: u64) -> f64 {
    let negative = (raw & DRM_S31_32_SIGN_BIT) != 0;
    let magnitude = raw & DRM_S31_32_MAX_MAGNITUDE;
    if magnitude == 0 {
        return 0.0;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "S31.32 decoding intentionally converts 63-bit fixed-point magnitude to f64"
    )]
    let value = (magnitude as f64) / DRM_S31_32_FRAC_SCALE;
    if negative { -value } else { value }
}

/// Safe controller managing the DRM/KMS CRTC `"CTM"` property and its property blob lifecycle.
///
/// Deduplicates unchanged matrices (issuing zero ioctls on steady frames), cleans up newly created
/// blobs on `set_property` errors so kernel blobs never leak, and releases superseded blobs only
/// after the replacement commit succeeds. Intentionally does not implement `Clone` so ownership of
/// the active kernel property blob ID (`active_blob`) remains unique.
#[derive(Debug)]
pub struct DrmCtmController {
    ctm_property: Option<property::Handle>,
    active_blob: Option<u64>,
    applied_words: Option<[u64; 9]>,
}

impl Default for DrmCtmController {
    fn default() -> Self {
        Self::unsupported()
    }
}

impl DrmCtmController {
    /// Returns a no-op controller representing a CRTC without hardware `"CTM"` support.
    #[must_use]
    pub const fn unsupported() -> Self {
        Self {
            ctm_property: None,
            active_blob: None,
            applied_words: None,
        }
    }

    /// Probes `crtc` on `drm` for a mutable blob `"CTM"` property.
    ///
    /// Returns [`Self::unsupported`] if the CRTC does not expose a writable `"CTM"` blob property
    /// or if querying CRTC properties fails.
    #[must_use]
    pub fn probe(drm: &impl ControlDevice, crtc: crtc::Handle) -> Self {
        let Ok(props) = drm.get_properties(crtc) else {
            debug!(
                ?crtc,
                "failed to query DRM CRTC properties; hardware CTM unavailable"
            );
            return Self::unsupported();
        };

        for (&handle, &raw_value) in props.iter() {
            let Ok(info) = drm.get_property(handle) else {
                continue;
            };
            if info.name().to_bytes() != b"CTM" {
                continue;
            }
            if !info.mutable() || !matches!(info.value_type(), property::ValueType::Blob) {
                debug!(
                    ?crtc,
                    ?handle,
                    mutable = info.mutable(),
                    value_type = ?info.value_type(),
                    "DRM CRTC CTM property is not a mutable blob; disabling hardware CTM"
                );
                return Self::unsupported();
            }

            let applied_words =
                (raw_value == 0).then(|| ColorTransformMatrix::IDENTITY.to_drm_ctm_words());
            debug!(
                ?crtc,
                ?handle,
                initial_blob = raw_value,
                "probed DRM CRTC hardware CTM support"
            );
            return Self {
                ctm_property: Some(handle),
                active_blob: None,
                applied_words,
            };
        }

        debug!(
            ?crtc,
            "DRM CRTC does not expose CTM property; hardware CTM unavailable"
        );
        Self::unsupported()
    }

    /// Returns `true` if this CRTC supports hardware CTM offload.
    #[must_use]
    pub const fn supported(&self) -> bool {
        self.ctm_property.is_some()
    }

    /// Returns the probed `"CTM"` property handle, if hardware CTM is supported.
    #[must_use]
    pub const fn ctm_property(&self) -> Option<property::Handle> {
        self.ctm_property
    }

    /// Returns the currently active kernel property blob ID created by this controller, if any.
    #[must_use]
    pub const fn active_blob_id(&self) -> Option<u64> {
        self.active_blob
    }

    /// Returns `true` if a non-identity hardware CTM blob is currently active on the CRTC.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active_blob.is_some()
    }

    /// Applies the color-temperature matrix for `kelvin` to `crtc` via its hardware `"CTM"`
    /// property.
    ///
    /// Returns `Ok(true)` if hardware CTM was applied (or was already up to date with zero
    /// ioctls), keeping fullscreen Direct Scanout eligible (`has_ctm_color_override = false`).
    /// Returns `Ok(false)` if this CRTC does not support hardware CTM.
    ///
    /// # Errors
    /// Returns an error if creating the DRM property blob or setting the CRTC `"CTM"` property
    /// fails. Any newly created blob is destroyed before returning the error.
    pub fn apply_kelvin(
        &mut self,
        drm: &impl ControlDevice,
        crtc: crtc::Handle,
        kelvin: u32,
    ) -> anyhow::Result<bool> {
        self.apply_matrix(drm, crtc, ColorTransformMatrix::from_kelvin(kelvin))
    }

    /// Applies `ctm` to `crtc` via its hardware `"CTM"` property.
    ///
    /// - Returns `Ok(false)` immediately (0 ioctls) when hardware CTM is unsupported.
    /// - Returns `Ok(true)` immediately (0 ioctls) when `ctm` encodes to the same S31.32 matrix
    ///   currently active on the CRTC.
    /// - When `ctm.is_identity()`, sets the `"CTM"` property to `0` (null blob bypass) and
    ///   destroys any prior owned blob.
    /// - Otherwise creates a new property blob, commits it via `set_property`, and destroys the
    ///   previous owned blob only after `set_property` succeeds (cleaning up the new blob on error
    ///   so kernel blobs never leak).
    ///
    /// # Errors
    /// Returns an error if creating the property blob or applying the `"CTM"` property fails.
    pub fn apply_matrix(
        &mut self,
        drm: &impl ControlDevice,
        crtc: crtc::Handle,
        ctm: ColorTransformMatrix,
    ) -> anyhow::Result<bool> {
        let Some(prop) = self.ctm_property else {
            return Ok(false);
        };

        let identity_words = ColorTransformMatrix::IDENTITY.to_drm_ctm_words();
        let encoded_words = ctm.to_drm_ctm_words();
        let is_identity = ctm.is_identity() || encoded_words == identity_words;
        let target_words = if is_identity {
            identity_words
        } else {
            encoded_words
        };

        if self.applied_words == Some(target_words) {
            return Ok(true);
        }

        if is_identity {
            self.clear_identity(drm, crtc, prop)?;
            self.applied_words = Some(target_words);
            debug!(?crtc, "cleared DRM CRTC CTM property to bypass identity");
            return Ok(true);
        }

        let blob_bytes = drm_ctm_words_to_blob(target_words);
        let blob_value = drm
            .create_property_blob(&blob_bytes)
            .with_context(|| format!("failed to create DRM CTM property blob for {crtc:?}"))?;
        let Some(new_blob_id) = blob_value.as_blob() else {
            bail!("DRM create_property_blob returned non-blob property value: {blob_value:?}");
        };

        if let Err(err) = drm.set_property(crtc, prop, new_blob_id) {
            self.discard_failed_blob(drm, crtc, new_blob_id);
            return Err(err).with_context(|| {
                format!("failed to apply DRM CTM property blob {new_blob_id} on {crtc:?}")
            });
        }
        self.replace_blob(drm, crtc, new_blob_id);
        self.applied_words = Some(target_words);
        debug!(?crtc, blob = new_blob_id, "applied DRM CRTC hardware CTM");
        Ok(true)
    }

    fn clear_identity(
        &mut self,
        drm: &impl ControlDevice,
        crtc: crtc::Handle,
        prop: property::Handle,
    ) -> anyhow::Result<()> {
        if let Err(err) = drm.set_property(crtc, prop, 0) {
            // Kernel CRTC state is now uncertain; invalidate dedup cache while keeping
            // `active_blob` intact so the owned blob is destroyed on the next commit/reset.
            self.applied_words = None;
            return Err(err).with_context(|| {
                format!("failed to clear DRM CRTC CTM property on {crtc:?} to bypass identity")
            });
        }
        if let Some(old_blob) = self.active_blob.take()
            && let Err(err) = drm.destroy_property_blob(old_blob)
        {
            warn!(
                ?crtc,
                blob = old_blob,
                error = %err,
                "failed to destroy superseded DRM CTM property blob after identity clear"
            );
        }
        Ok(())
    }

    fn discard_failed_blob(
        &mut self,
        drm: &impl ControlDevice,
        crtc: crtc::Handle,
        new_blob_id: u64,
    ) {
        // Invalidate cached dedup state while keeping `active_blob` intact so the previous
        // owned blob will still be destroyed on the next successful commit or `reset()`.
        self.applied_words = None;
        if let Err(cleanup_err) = drm.destroy_property_blob(new_blob_id) {
            warn!(
                ?crtc,
                blob = new_blob_id,
                error = %cleanup_err,
                "failed to destroy newly created DRM CTM blob after set_property error"
            );
        }
    }

    fn replace_blob(&mut self, drm: &impl ControlDevice, crtc: crtc::Handle, new_blob_id: u64) {
        let superseded = self
            .active_blob
            .replace(new_blob_id)
            .filter(|&id| id != new_blob_id);
        if let Some(old_blob) = superseded
            && let Err(err) = drm.destroy_property_blob(old_blob)
        {
            warn!(
                ?crtc,
                blob = old_blob,
                error = %err,
                "failed to destroy previous DRM CTM property blob after replacement"
            );
        }
    }

    /// Clears any active CTM property on `crtc` back to bypass identity (`0`) and destroys any
    /// owned kernel blob (intended for VT switch pause and compositor shutdown).
    ///
    /// Invalidates cached deduplication state so a subsequent [`Self::apply_kelvin`] or
    /// [`Self::apply_matrix`] after VT resume re-programs the CRTC hardware cleanly.
    pub fn reset(&mut self, drm: &impl ControlDevice, crtc: crtc::Handle) {
        let Some(prop) = self.ctm_property else {
            return;
        };

        if let Err(err) = drm.set_property(crtc, prop, 0) {
            warn!(
                ?crtc,
                error = %err,
                "failed to reset DRM CRTC CTM property to bypass identity"
            );
        }
        if let Some(old_blob) = self.active_blob.take()
            && let Err(err) = drm.destroy_property_blob(old_blob)
        {
            warn!(
                ?crtc,
                blob = old_blob,
                error = %err,
                "failed to destroy DRM CTM property blob during reset"
            );
        }
        self.applied_words = None;
    }

    /// Records that an atomic modeset commit cleared `"CTM"` to bypass identity (`0`), destroying
    /// any owned kernel blob and priming the deduplication cache so steady-state HDR ticks issue
    /// zero legacy `set_property` ioctls.
    pub fn mark_cleared_atomically(&mut self, drm: &impl ControlDevice) {
        if self.ctm_property.is_none() {
            return;
        }
        if let Some(old_blob) = self.active_blob.take()
            && let Err(err) = drm.destroy_property_blob(old_blob)
        {
            warn!(
                blob = old_blob,
                error = %err,
                "failed to destroy DRM CTM property blob after atomic clear"
            );
        }
        self.applied_words = Some(ColorTransformMatrix::IDENTITY.to_drm_ctm_words());
    }

    #[cfg(test)]
    pub(crate) fn from_probed_property_for_test(
        prop: property::Handle,
        initial_is_identity: bool,
    ) -> Self {
        Self {
            ctm_property: Some(prop),
            active_blob: None,
            applied_words: initial_is_identity
                .then(|| ColorTransformMatrix::IDENTITY.to_drm_ctm_words()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        collections::HashSet,
        fs::File,
        io,
        num::NonZeroU32,
        os::fd::{AsFd, BorrowedFd},
    };

    use smithay::reexports::drm::{
        Device as BasicDrmDevice,
        control::{Device as ControlDevice, ResourceHandle, crtc, property},
    };

    use super::{
        ColorTransformMatrix, DRM_CTM_BLOB_BYTE_LEN, DRM_S31_32_MAX_MAGNITUDE, DRM_S31_32_SIGN_BIT,
        DrmCtmController, MAX_TEMPERATURE_K, MIN_TEMPERATURE_K, NEUTRAL_TEMPERATURE_K,
        decode_drm_s31_32, encode_drm_s31_32,
    };

    #[derive(Default)]
    struct FakeDrmState {
        next_blob_id: u64,
        live_blobs: HashSet<u64>,
        created_blobs: Vec<(u64, usize)>,
        destroyed_blobs: Vec<u64>,
        set_calls: Vec<(u32, u32, u64)>,
        fail_set_property: bool,
        fail_create_blob: bool,
    }

    struct FakeDrmDevice {
        dummy_fd: File,
        state: RefCell<FakeDrmState>,
    }

    impl FakeDrmDevice {
        fn new() -> Self {
            Self {
                dummy_fd: File::open("/dev/null").expect("open /dev/null for mock DRM fd"),
                state: RefCell::new(FakeDrmState {
                    next_blob_id: 100,
                    ..FakeDrmState::default()
                }),
            }
        }
    }

    impl AsFd for FakeDrmDevice {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.dummy_fd.as_fd()
        }
    }

    impl BasicDrmDevice for FakeDrmDevice {}

    impl ControlDevice for FakeDrmDevice {
        fn set_property<T: ResourceHandle>(
            &self,
            handle: T,
            prop: property::Handle,
            value: property::RawValue,
        ) -> io::Result<()> {
            let mut st = self.state.borrow_mut();
            st.set_calls.push((handle.into(), prop.into(), value));
            if st.fail_set_property {
                return Err(io::Error::other("simulated set_property failure"));
            }
            Ok(())
        }

        fn create_property_blob<T>(&self, _data: &T) -> io::Result<property::Value<'static>> {
            let mut st = self.state.borrow_mut();
            if st.fail_create_blob {
                return Err(io::Error::other("simulated create_property_blob failure"));
            }
            let id = st.next_blob_id;
            st.next_blob_id += 1;
            st.live_blobs.insert(id);
            st.created_blobs.push((id, std::mem::size_of::<T>()));
            Ok(property::Value::Blob(id))
        }

        fn destroy_property_blob(&self, blob: u64) -> io::Result<()> {
            let mut st = self.state.borrow_mut();
            st.live_blobs.remove(&blob);
            st.destroyed_blobs.push(blob);
            Ok(())
        }
    }

    fn test_crtc() -> crtc::Handle {
        crtc::Handle::from(NonZeroU32::new(42).expect("non-zero crtc"))
    }

    fn test_prop() -> property::Handle {
        property::Handle::from(NonZeroU32::new(77).expect("non-zero prop"))
    }

    #[test]
    fn encode_and_decode_drm_s31_32_sign_magnitude_exact_cases() {
        for (value, expected) in [(0.0, 0), (-0.0, 0), (1.0, 1_u64 << 32)] {
            assert_eq!(encode_drm_s31_32(value), expected);
        }
        // Critical Linux DRM invariant: -1.0 is sign-magnitude `(1 << 63) | (1 << 32)`,
        // NOT two's complement `0xFFFF_FFFF_0000_0000`!
        assert_eq!(encode_drm_s31_32(-1.0), DRM_S31_32_SIGN_BIT | (1_u64 << 32));
        assert_ne!(encode_drm_s31_32(-1.0), 0xFFFF_FFFF_0000_0000_u64);

        for (value, expected) in [
            (0.5, 1_u64 << 31),
            (-0.25, DRM_S31_32_SIGN_BIT | (1_u64 << 30)),
            (2.5, (2_u64 << 32) | (1_u64 << 31)),
        ] {
            assert_eq!(encode_drm_s31_32(value), expected);
        }

        for &val in &[0.0_f64, 1.0, -1.0, 0.5, -0.25, 2.5, -3.75] {
            let decoded = decode_drm_s31_32(encode_drm_s31_32(val));
            assert!(
                (decoded - val).abs() < 1e-9,
                "round-trip mismatch for {val}: decoded {decoded}"
            );
        }

        // Negative zero decodes to canonical +0.0 (non-negative).
        let neg_zero_decoded = decode_drm_s31_32(encode_drm_s31_32(-0.0));
        assert_eq!(neg_zero_decoded, 0.0);
        assert!(!neg_zero_decoded.is_sign_negative());
        // Raw sign-bit-only value (negative zero) also decodes cleanly to +0.0.
        assert_eq!(decode_drm_s31_32(DRM_S31_32_SIGN_BIT), 0.0);
    }

    #[test]
    fn encode_drm_s31_32_handles_nan_inf_subnormal_and_overflow_clamping() {
        for value in [f64::NAN, -1e-20, 1e-20] {
            assert_eq!(encode_drm_s31_32(value), 0);
        }

        assert_eq!(encode_drm_s31_32(f64::INFINITY), DRM_S31_32_MAX_MAGNITUDE);
        assert_eq!(
            encode_drm_s31_32(f64::NEG_INFINITY),
            DRM_S31_32_SIGN_BIT | DRM_S31_32_MAX_MAGNITUDE
        );

        // Exact S31.32 boundary assertions:
        // - 2^31 * 2^32 = 2^63, which exceeds max magnitude (2^63 - 1) and must clamp cleanly.
        let two_pow_31 = f64::from(1_u32 << 31);
        assert_eq!(encode_drm_s31_32(two_pow_31), DRM_S31_32_MAX_MAGNITUDE);
        assert_eq!(
            encode_drm_s31_32(-two_pow_31),
            DRM_S31_32_SIGN_BIT | DRM_S31_32_MAX_MAGNITUDE
        );

        // - The largest IEEE 754 f64 strictly below 2^31 is `2^31 - 2^-22`, whose scaled integer
        //   is exact `(2^63 - 2^10) = (1 << 63) - 1024` and must NOT clamp.
        let largest_below_two_pow_31 = two_pow_31 - 2.0_f64.powi(-22);
        let expected_largest_unclamped = (1_u64 << 63) - 1024;
        assert_eq!(
            encode_drm_s31_32(largest_below_two_pow_31),
            expected_largest_unclamped
        );
        assert_eq!(
            encode_drm_s31_32(-largest_below_two_pow_31),
            DRM_S31_32_SIGN_BIT | expected_largest_unclamped
        );

        // - Extreme finite bounds (`f64::MAX` / `f64::MIN`) clamp cleanly without overflow.
        for (positive, negative) in [(f64::MAX, f64::MIN), (1e15, -1e15)] {
            assert_eq!(encode_drm_s31_32(positive), DRM_S31_32_MAX_MAGNITUDE);
            assert_eq!(
                encode_drm_s31_32(negative),
                DRM_S31_32_SIGN_BIT | DRM_S31_32_MAX_MAGNITUDE
            );
        }
    }

    #[test]
    fn from_kelvin_neutral_is_identity_and_warmer_temps_monotonically_attenuate_blue() {
        let neutral = ColorTransformMatrix::from_kelvin(NEUTRAL_TEMPERATURE_K);
        assert_eq!(neutral, ColorTransformMatrix::IDENTITY);
        assert!(neutral.is_identity());

        let temps = [6500_u32, 4500, 3400, 2700, 1500];
        let mut prev_blue = f64::INFINITY;
        let mut prev_green = f64::INFINITY;

        for &k in &temps {
            let ctm = ColorTransformMatrix::from_kelvin(k);
            let r = ctm.matrix[0];
            let g = ctm.matrix[4];
            let b = ctm.matrix[8];

            // Off-diagonal terms must be exact 0.0.
            for idx in [1, 2, 3, 5, 6, 7] {
                assert_eq!(ctm.matrix[idx], 0.0, "off-diagonal entry {idx} at {k}K");
            }

            // All diagonal gains finite and bounded in [0.0, 1.0].
            for (name, val) in [("r", r), ("g", g), ("b", b)] {
                assert!(
                    val.is_finite() && (0.0..=1.0).contains(&val),
                    "{name}={val} out of [0, 1] at {k}K"
                );
            }

            // Warmer temperatures preserve red=1.0 and monotonically decrease green & blue.
            assert!((r - 1.0).abs() < 1e-12, "expected r=1.0 at {k}K, got {r}");
            assert!(
                g < prev_green,
                "green gain must decrease monotonically: {k}K had {g} vs prev {prev_green}"
            );
            assert!(
                b < prev_blue,
                "blue gain must decrease monotonically: {k}K had {b} vs prev {prev_blue}"
            );
            if k < NEUTRAL_TEMPERATURE_K {
                assert!(!ctm.is_identity(), "{k}K must not be treated as identity");
            }

            prev_green = g;
            prev_blue = b;
        }

        // Clamping beyond [MIN_TEMPERATURE_K, MAX_TEMPERATURE_K] matches the endpoints cleanly.
        assert_eq!(
            ColorTransformMatrix::from_kelvin(500),
            ColorTransformMatrix::from_kelvin(MIN_TEMPERATURE_K)
        );
        assert_eq!(
            ColorTransformMatrix::from_kelvin(25_000),
            ColorTransformMatrix::from_kelvin(MAX_TEMPERATURE_K)
        );

        // Cooler temperatures (> 6500K) remain bounded in [0.0, 1.0] and attenuate red relative to blue.
        let cool = ColorTransformMatrix::from_kelvin(MAX_TEMPERATURE_K);
        assert!(!cool.is_identity());
        assert!(cool.matrix[0] < cool.matrix[8]);
        for v in cool.matrix {
            assert!(v.is_finite() && (0.0..=1.0).contains(&v));
        }
    }

    #[test]
    fn to_drm_ctm_blob_has_72_bytes_in_little_endian_s31_32_layout() {
        let ctm = ColorTransformMatrix {
            matrix: [1.0, -0.5, 0.25, 0.0, 0.75, -1.0, 0.0, 0.0, 0.5],
        };
        let blob = ctm.to_drm_ctm_blob();
        assert_eq!(blob.len(), DRM_CTM_BLOB_BYTE_LEN);
        assert_eq!(blob.len(), 72);

        for (idx, &expected_f64) in ctm.matrix.iter().enumerate() {
            let offset = idx * 8;
            let raw =
                u64::from_le_bytes(blob[offset..offset + 8].try_into().expect("8-byte slice"));
            assert_eq!(raw, encode_drm_s31_32(expected_f64));
            let decoded = decode_drm_s31_32(raw);
            assert!((decoded - expected_f64).abs() < 1e-9);
        }
    }

    fn assert_inactive(ctrl: &DrmCtmController) {
        assert!(!ctrl.is_active());
        assert_eq!(ctrl.active_blob_id(), None);
    }

    fn assert_only_live_blob(drm: &FakeDrmDevice, id: u64) {
        let st = drm.state.borrow();
        assert_eq!(st.live_blobs.len(), 1);
        assert!(st.live_blobs.contains(&id));
    }

    #[test]
    fn unsupported_controller_is_strict_noop() {
        let drm = FakeDrmDevice::new();
        let crtc = test_crtc();
        let mut ctrl = DrmCtmController::unsupported();

        assert_unsupported(&ctrl);

        assert!(!ctrl.apply_kelvin(&drm, crtc, 3400).expect("apply warm"));
        assert!(!ctrl.apply_kelvin(&drm, crtc, 6500).expect("apply neutral"));
        ctrl.reset(&drm, crtc);

        let st = drm.state.borrow();
        assert!(st.created_blobs.is_empty());
        assert!(st.destroyed_blobs.is_empty());
        assert!(st.set_calls.is_empty());
    }

    fn assert_unsupported(ctrl: &DrmCtmController) {
        assert!(!ctrl.supported());
        assert!(!ctrl.is_active());
        assert_eq!(ctrl.ctm_property(), None);
        assert_eq!(ctrl.active_blob_id(), None);
    }

    #[test]
    fn controller_deduplicates_replaces_blobs_cleans_up_on_error_and_resets() {
        let drm = FakeDrmDevice::new();
        let crtc = test_crtc();
        let prop = test_prop();
        let mut ctrl = DrmCtmController::from_probed_property_for_test(prop, true);

        assert!(ctrl.supported());
        assert!(!ctrl.is_active());

        check_initial_programming(&mut ctrl, &drm, crtc);
        check_failed_replacement(&mut ctrl, &drm, crtc);
        check_clear_and_resume(&mut ctrl, &drm, crtc);
    }

    fn check_initial_programming(
        ctrl: &mut DrmCtmController,
        drm: &FakeDrmDevice,
        crtc: crtc::Handle,
    ) {
        // Initial neutral 6500K when CRTC already has null blob (0) must issue 0 ioctls.
        assert!(ctrl.apply_kelvin(drm, crtc, 6500).expect("neutral noop"));
        assert_eq!(drm.state.borrow().set_calls.len(), 0);
        assert_eq!(drm.state.borrow().created_blobs.len(), 0);

        // Apply 3400K: creates blob 100 (72 bytes) and sets CRTC property.
        let applied = ctrl.apply_kelvin(drm, crtc, 3400).expect("apply 3400K");
        assert!(applied);
        assert!(ctrl.is_active());
        assert_eq!(ctrl.active_blob_id(), Some(100));
        {
            let st = drm.state.borrow();
            assert_eq!(st.created_blobs, vec![(100, DRM_CTM_BLOB_BYTE_LEN)]);
            assert_eq!(st.set_calls, vec![(42, 77, 100)]);
            assert!(st.destroyed_blobs.is_empty());
        }
        assert!(drm.state.borrow().live_blobs.contains(&100));

        // Repeating 3400K must deduplicate with 0 additional ioctls!
        let repeated = ctrl.apply_kelvin(drm, crtc, 3400).expect("dedup 3400K");
        assert!(repeated);
        assert_eq!(drm.state.borrow().created_blobs.len(), 1);
        assert_eq!(drm.state.borrow().set_calls.len(), 1);

        // Changing to 2700K creates blob 101, applies it, then destroys old blob 100.
        let changed = ctrl.apply_kelvin(drm, crtc, 2700).expect("apply 2700K");
        assert!(changed);
        assert_eq!(ctrl.active_blob_id(), Some(101));
        {
            let st = drm.state.borrow();
            assert_eq!(st.created_blobs.len(), 2);
            assert_eq!(st.set_calls.last(), Some(&(42, 77, 101)));
            assert_eq!(st.destroyed_blobs, vec![100]);
        }
        assert_only_live_blob(drm, 101);
    }

    fn check_failed_replacement(
        ctrl: &mut DrmCtmController,
        drm: &FakeDrmDevice,
        crtc: crtc::Handle,
    ) {
        // Simulated set_property failure while switching to 4500K must destroy newly created blob
        // 102, preserve active blob 101 intact (no blob leak!), and invalidate dedup state so
        // re-applying the previously active temperature (2700K) re-issues set_property.
        drm.state.borrow_mut().fail_set_property = true;
        let err = ctrl.apply_kelvin(drm, crtc, 4500);
        assert!(err.is_err(), "expected set_property failure to propagate");
        assert_eq!(ctrl.active_blob_id(), Some(101));
        {
            let st = drm.state.borrow();
            assert_eq!(st.destroyed_blobs, vec![100, 102]);
        }
        assert_only_live_blob(drm, 101);
        drm.state.borrow_mut().fail_set_property = false;

        // Re-applying 2700K after the set_property error MUST NOT falsely deduplicate; it creates
        // blob 103, re-issues set_property, and destroys superseded blob 101.
        let sets_before_reapply = drm.state.borrow().set_calls.len();
        assert!(
            ctrl.apply_kelvin(drm, crtc, 2700)
                .expect("reapply 2700K after error")
        );
        assert_eq!(drm.state.borrow().set_calls.len(), sets_before_reapply + 1);
        assert_eq!(ctrl.active_blob_id(), Some(103));
        {
            let st = drm.state.borrow();
            assert_eq!(st.set_calls.last(), Some(&(42, 77, 103)));
            assert_eq!(st.destroyed_blobs, vec![100, 102, 101]);
        }
        assert_only_live_blob(drm, 103);
    }

    fn check_clear_and_resume(
        ctrl: &mut DrmCtmController,
        drm: &FakeDrmDevice,
        crtc: crtc::Handle,
    ) {
        // Returning to neutral 6500K sets CTM property to 0 (null blob) and destroys blob 103.
        assert!(ctrl.apply_kelvin(drm, crtc, 6500).expect("clear to 6500K"));
        assert_inactive(ctrl);
        {
            let st = drm.state.borrow();
            assert_eq!(st.set_calls.last(), Some(&(42, 77, 0)));
            assert!(st.live_blobs.is_empty());
            assert_eq!(st.destroyed_blobs, vec![100, 102, 101, 103]);
        }

        // Repeating neutral 6500K deduplicates with 0 ioctls.
        let prev_sets = drm.state.borrow().set_calls.len();
        assert!(ctrl.apply_kelvin(drm, crtc, 6500).expect("dedup 6500K"));
        assert_eq!(drm.state.borrow().set_calls.len(), prev_sets);

        // Apply 3400K again, then reset (e.g. VT pause): clears CRTC to 0, destroys blob, and
        // invalidates dedup cache so VT resume re-applies cleanly.
        let reapplied = ctrl.apply_kelvin(drm, crtc, 3400).expect("apply 3400K");
        assert!(reapplied);
        assert_eq!(ctrl.active_blob_id(), Some(104));
        ctrl.reset(drm, crtc);
        assert_inactive(ctrl);
        assert!(drm.state.borrow().live_blobs.is_empty());
        assert_eq!(drm.state.borrow().set_calls.last(), Some(&(42, 77, 0)));

        // After VT resume, applying 6500K re-writes 0 once because dedup state was invalidated.
        let sets_before_resume = drm.state.borrow().set_calls.len();
        assert!(ctrl.apply_kelvin(drm, crtc, 6500).expect("resume neutral"));
        assert_eq!(drm.state.borrow().set_calls.len(), sets_before_resume + 1);
    }

    #[test]
    fn off_diagonal_nan_matrix_encoding_to_identity_uses_bypass_and_drops_blob() {
        let drm = FakeDrmDevice::new();
        let crtc = test_crtc();
        let prop = test_prop();
        let mut ctrl = DrmCtmController::from_probed_property_for_test(prop, true);

        // Establish an active non-identity blob first.
        assert!(ctrl.apply_kelvin(&drm, crtc, 3400).expect("apply warm"));
        assert_eq!(ctrl.active_blob_id(), Some(100));

        // An off-diagonal NaN encodes to 0 in S31.32, yielding exact identity words even though
        // `ctm.is_identity()` is false. `apply_matrix` must still take the identity bypass path so
        // `active_blob` is cleared and destroyed rather than allocating an identity blob.
        let nan_identity = ColorTransformMatrix {
            matrix: [1.0, f64::NAN, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
        };
        assert!(!nan_identity.is_identity());
        assert!(
            ctrl.apply_matrix(&drm, crtc, nan_identity)
                .expect("apply off-diagonal NaN matrix")
        );
        assert_inactive(&ctrl);
        {
            let st = drm.state.borrow();
            assert_eq!(st.created_blobs.len(), 1);
            let last_set = st.set_calls.last();
            assert_eq!(last_set, Some(&(42, 77, 0)));
            assert!(st.live_blobs.is_empty());
            assert_eq!(st.destroyed_blobs, vec![100]);
        }

        // Subsequent exact identity call deduplicates with 0 ioctls.
        let sets_after_nan = drm.state.borrow().set_calls.len();
        assert!(ctrl.apply_kelvin(&drm, crtc, 6500).expect("dedup identity"));
        assert_eq!(drm.state.borrow().set_calls.len(), sets_after_nan);
    }

    #[test]
    fn reset_destroys_active_blob_and_clears_dedup_state_even_when_set_property_fails() {
        let drm = FakeDrmDevice::new();
        let crtc = test_crtc();
        let prop = test_prop();
        let mut ctrl = DrmCtmController::from_probed_property_for_test(prop, true);

        assert!(ctrl.apply_kelvin(&drm, crtc, 3400).expect("apply 3400K"));
        assert_eq!(ctrl.active_blob_id(), Some(100));
        assert!(drm.state.borrow().live_blobs.contains(&100));

        // Fail `set_property` during `reset()` (e.g. DRM master already dropped on VT switch):
        // owned blob 100 must still be destroyed and `applied_words` must still be cleared!
        drm.state.borrow_mut().fail_set_property = true;
        ctrl.reset(&drm, crtc);
        assert!(!ctrl.is_active());
        assert_eq!(ctrl.active_blob_id(), None);
        {
            let st = drm.state.borrow();
            assert!(st.live_blobs.is_empty());
            assert_eq!(st.destroyed_blobs, vec![100]);
        }

        // Once DRM master returns, re-applying 3400K must re-create a blob and re-issue
        // `set_property` because `applied_words` was cleared.
        drm.state.borrow_mut().fail_set_property = false;
        let sets_before = drm.state.borrow().set_calls.len();
        assert!(
            ctrl.apply_kelvin(&drm, crtc, 3400)
                .expect("re-apply 3400K after failed reset")
        );
        assert_eq!(drm.state.borrow().set_calls.len(), sets_before + 1);
        assert_eq!(ctrl.active_blob_id(), Some(101));
    }

    #[test]
    fn mark_cleared_atomically_destroys_blob_without_ioctl_and_dedups_identity() {
        let drm = FakeDrmDevice::new();
        let crtc = test_crtc();
        let prop = test_prop();
        let mut ctrl = DrmCtmController::from_probed_property_for_test(prop, true);

        assert!(ctrl.apply_kelvin(&drm, crtc, 3400).expect("apply 3400K"));
        assert_eq!(ctrl.active_blob_id(), Some(100));
        assert_eq!(drm.state.borrow().set_calls.len(), 1);

        // Unified HDR atomic modeset clears `CTM = 0` in the atomic commit itself:
        // `mark_cleared_atomically` must destroy blob 100 without issuing a legacy `set_property`
        // ioctl and prime identity deduplication.
        ctrl.mark_cleared_atomically(&drm);
        assert_inactive(&ctrl);
        {
            let st = drm.state.borrow();
            assert_eq!(st.set_calls.len(), 1);
            assert!(st.live_blobs.is_empty());
            assert_eq!(st.destroyed_blobs, vec![100]);
        }

        // Steady-state HDR ticks calling `apply_matrix(IDENTITY)` or `apply_kelvin(6500)` must
        // issue zero `set_property` ioctls.
        assert!(
            ctrl.apply_matrix(&drm, crtc, ColorTransformMatrix::IDENTITY)
                .expect("dedup identity after atomic clear")
        );
        assert!(
            ctrl.apply_kelvin(&drm, crtc, 6500)
                .expect("dedup 6500K after atomic clear")
        );
        assert_eq!(drm.state.borrow().set_calls.len(), 1);

        // Returning to SDR with a warm temperature must allocate a new blob and commit normally.
        assert!(ctrl.apply_kelvin(&drm, crtc, 3400).expect("reapply 3400K"));
        assert_eq!(drm.state.borrow().set_calls.len(), 2);
        assert_eq!(ctrl.active_blob_id(), Some(101));

        // Unsupported controllers remain a clean no-op with zero ioctls.
        let mut unsupported = DrmCtmController::unsupported();
        unsupported.mark_cleared_atomically(&drm);
        assert_eq!(drm.state.borrow().set_calls.len(), 2);
    }
}
