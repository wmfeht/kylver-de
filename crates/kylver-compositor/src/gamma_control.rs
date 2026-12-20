// SPDX-License-Identifier: MIT

//! Standard `zwlr_gamma_control_v1` (v1) protocol server and pure Gamma ↔ Night Light
//! [`ColorControlArbiter`].
//!
//! This module implements:
//! - Safe [`GammaLut`] storage with identity ramp construction and Linux DRM/KMS
//!   `struct drm_color_lut` blob serialization (`8` bytes/entry).
//! - Exclusive per-[`OutputId`] `zwlr_gamma_control_v1` ownership, bounded non-blocking `set_gamma`
//!   file-descriptor validation (`MAX_GAMMA_LUT_SIZE = 4096`), and automatic reset/Night Light
//!   resume notifications on destroy, client disconnect, or output disable/removal.
//! - Pure [`resolve_output_color_policy`] / [`ColorControlArbiter`] arbitrating between external
//!   gamma clients (`wlsunset`, `gammastep`, `colord`) and built-in Night Light (`CTM` hardware
//!   offload vs GPU shader fallback).
//!
//! This module is 100% safe Rust (zero `unsafe`).

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
    fs::File,
    io,
    os::{fd::OwnedFd, unix::fs::FileExt},
};

use kylver_core::OutputId;
use rustix::{
    fs::{FileType, OFlags, fcntl_getfl, fcntl_setfl, fstat},
    io::{Errno, read as rustix_read},
};
use smithay::reexports::{
    wayland_protocols_wlr::gamma_control::v1::server::{
        zwlr_gamma_control_manager_v1::{self, ZwlrGammaControlManagerV1},
        zwlr_gamma_control_v1::{self, Error as GammaControlError, ZwlrGammaControlV1},
    },
    wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
    },
};
use tracing::{debug, warn};

use crate::{
    ctm::{ColorTransformMatrix, NEUTRAL_TEMPERATURE_K},
    state::KylverState,
};

/// Upper safety bound on the number of entries per RGB channel ramp accepted by `set_gamma`.
pub const MAX_GAMMA_LUT_SIZE: usize = 4096;

/// Default gamma LUT ramp length advertised when an output has not had a hardware CRTC
/// `"GAMMA_LUT_SIZE"` explicitly reported (e.g. headless/nested backends).
pub const DEFAULT_GAMMA_LUT_SIZE: u32 = 256;

/// Byte size of a single Linux KMS `struct drm_color_lut { __u16 red, green, blue, reserved; }`.
pub const DRM_COLOR_LUT_ENTRY_BYTES: usize = 8;

/// Monotonic identifier assigned to each `zwlr_gamma_control_v1` protocol resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GammaControlId(u64);

/// 16-bit per-channel RGB gamma lookup table (`red`, `green`, `blue` ramps of equal length `size`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GammaLut {
    /// Number of entries in each channel ramp (`1..=MAX_GAMMA_LUT_SIZE`).
    pub size: usize,
    /// Red channel 16-bit ramp values.
    pub red: Vec<u16>,
    /// Green channel 16-bit ramp values.
    pub green: Vec<u16>,
    /// Blue channel 16-bit ramp values.
    pub blue: Vec<u16>,
}

/// Validation or I/O error returned while decoding a `zwlr_gamma_control_v1::set_gamma` payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GammaLutError {
    /// Ramp size is zero or exceeds [`MAX_GAMMA_LUT_SIZE`].
    InvalidSize {
        /// Requested ramp size.
        size: usize,
    },
    /// Supplied byte buffer or file descriptor length did not equal `3 * size * 2` bytes.
    InvalidByteLength {
        /// Expected exact payload length in bytes.
        expected: usize,
        /// Observed byte length.
        actual: usize,
    },
    /// Non-regular file descriptor would block before supplying all required gamma bytes.
    WouldBlock,
    /// File descriptor refers to an unsupported file type (e.g. character/block device, directory,
    /// or symlink) rather than a regular file, `memfd`, pipe, or socket.
    UnsupportedFileType,
    /// Underlying OS error while inspecting or reading the gamma table file descriptor.
    Io(String),
}

impl fmt::Display for GammaLutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSize { size } => write!(
                f,
                "invalid gamma LUT size {size} (must be 1..={MAX_GAMMA_LUT_SIZE})"
            ),
            Self::InvalidByteLength { expected, actual } => write!(
                f,
                "invalid gamma LUT payload length: expected {expected} bytes, got {actual}"
            ),
            Self::WouldBlock => {
                f.write_str("gamma LUT file descriptor blocked before delivering complete table")
            }
            Self::UnsupportedFileType => f.write_str(
                "gamma LUT file descriptor must be a regular file, memfd, pipe, or socket",
            ),
            Self::Io(msg) => write!(f, "failed to read gamma LUT file descriptor: {msg}"),
        }
    }
}

impl std::error::Error for GammaLutError {}

impl GammaLut {
    /// Builds a linear identity gamma lookup table of length `size` spanning `0..=65535`.
    ///
    /// For `size == 0`, returns an empty LUT. For `size == 1`, returns `[u16::MAX]` per channel.
    /// For `size >= 2`, linearly interpolates from `0` at index `0` to `u16::MAX` at index
    /// `size - 1` with nearest-integer rounding (exact `i * 257` for `size == 256`).
    #[must_use]
    pub fn identity(size: usize) -> Self {
        if size == 0 {
            return Self {
                size: 0,
                red: Vec::new(),
                green: Vec::new(),
                blue: Vec::new(),
            };
        }

        let mut ramp = Vec::with_capacity(size);
        if size == 1 {
            ramp.push(u16::MAX);
        } else {
            let denom = u64::try_from(size - 1).unwrap_or(u64::MAX);
            for i in 0..size {
                let idx = u64::try_from(i).unwrap_or(0);
                let val = (idx.saturating_mul(u64::from(u16::MAX)) + (denom / 2)) / denom;
                let sample = u16::try_from(val).unwrap_or(u16::MAX);
                ramp.push(sample);
            }
        }

        Self {
            size,
            red: ramp.clone(),
            green: ramp.clone(),
            blue: ramp,
        }
    }

    /// Parses a raw `zwlr_gamma_control_v1` byte payload (`red`, `green`, `blue` contiguous native
    /// `u16` arrays totaling exactly `3 * size * 2` bytes) into a [`GammaLut`].
    ///
    /// # Errors
    /// Returns [`GammaLutError::InvalidSize`] if `size == 0` or `size > MAX_GAMMA_LUT_SIZE`, or
    /// [`GammaLutError::InvalidByteLength`] if `bytes.len() != 3 * size * 2`.
    pub fn from_bytes(size: usize, bytes: &[u8]) -> Result<Self, GammaLutError> {
        let expected = expected_gamma_byte_len(size)?;
        if bytes.len() != expected {
            return Err(GammaLutError::InvalidByteLength {
                expected,
                actual: bytes.len(),
            });
        }

        let channel_bytes = size * 2;
        let red = decode_u16_channel(&bytes[..channel_bytes], size);
        let green = decode_u16_channel(&bytes[channel_bytes..channel_bytes * 2], size);
        let blue = decode_u16_channel(&bytes[channel_bytes * 2..], size);

        Ok(Self {
            size,
            red,
            green,
            blue,
        })
    }

    /// Serializes this lookup table into the exact Linux KMS `GAMMA_LUT` property blob payload
    /// (`struct drm_color_lut { __u16 red, green, blue, reserved; }`, 8 little-endian bytes per
    /// entry with `reserved = 0`).
    #[must_use]
    pub fn to_drm_lut_blob(&self) -> Vec<u8> {
        let count = self
            .size
            .min(self.red.len())
            .min(self.green.len())
            .min(self.blue.len());
        let mut blob = Vec::with_capacity(count.saturating_mul(DRM_COLOR_LUT_ENTRY_BYTES));
        for i in 0..count {
            blob.extend_from_slice(&self.red[i].to_le_bytes());
            blob.extend_from_slice(&self.green[i].to_le_bytes());
            blob.extend_from_slice(&self.blue[i].to_le_bytes());
            blob.extend_from_slice(&0_u16.to_le_bytes());
        }
        blob
    }
}

/// Computes the exact required wire byte length (`3 * size * 2`) for a gamma table of `size`
/// entries, enforcing `1 <= size <= MAX_GAMMA_LUT_SIZE`.
fn expected_gamma_byte_len(size: usize) -> Result<usize, GammaLutError> {
    if size == 0 || size > MAX_GAMMA_LUT_SIZE {
        return Err(GammaLutError::InvalidSize { size });
    }
    size.checked_mul(6)
        .ok_or(GammaLutError::InvalidSize { size })
}

fn decode_u16_channel(bytes: &[u8], count: usize) -> Vec<u16> {
    let mut out = Vec::with_capacity(count);
    for &chunk in bytes.as_chunks::<2>().0 {
        out.push(u16::from_ne_bytes(chunk));
    }
    out
}

/// Safely reads and validates a `zwlr_gamma_control_v1::set_gamma` file descriptor without ever
/// blocking the compositor main loop or allocating beyond [`MAX_GAMMA_LUT_SIZE`].
///
/// Only the following descriptor types are accepted:
/// - `FileType::RegularFile` (`memfd` / regular files): checked via `fstat` for exact byte length
///   `3 * size * 2` and read starting at offset `0` via `FileExt::read_at` (independent of the
///   caller's seek cursor), plus a trailing 1-byte probe to reject concurrent growth.
/// - `FileType::Fifo | FileType::Socket` (pipes / Unix sockets): switched to `O_NONBLOCK` and read
///   with a strict `expected + 1` byte bound.
/// - All other file types (`CharacterDevice`, `BlockDevice`, `Directory`, `Symlink`, `Unknown`)
///   are rejected immediately with [`GammaLutError::UnsupportedFileType`] before any `fcntl` or
///   `read` syscall.
///
/// # Errors
/// Returns a [`GammaLutError`] if `size` is invalid, the descriptor has an unsupported file type,
/// is short/oversized/blocking, or reading fails.
pub fn read_gamma_lut_from_fd(fd: OwnedFd, size: usize) -> Result<GammaLut, GammaLutError> {
    let expected = expected_gamma_byte_len(size)?;
    let stat = fstat(&fd).map_err(|err| GammaLutError::Io(err.to_string()))?;
    let file_type = FileType::from_raw_mode(stat.st_mode);

    match file_type {
        FileType::RegularFile => read_regular_lut(fd, stat.st_size, size, expected),
        FileType::Fifo | FileType::Socket => read_stream_lut(fd, size, expected),
        FileType::CharacterDevice
        | FileType::BlockDevice
        | FileType::Directory
        | FileType::Symlink
        | FileType::Unknown => Err(GammaLutError::UnsupportedFileType),
    }
}

fn read_at_retry(file: &File, buf: &mut [u8], offset: u64) -> Result<usize, GammaLutError> {
    loop {
        match file.read_at(buf, offset) {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            result => return result.map_err(|err| GammaLutError::Io(err.to_string())),
        }
    }
}

fn read_regular_lut(
    fd: OwnedFd,
    file_size: i64,
    size: usize,
    expected: usize,
) -> Result<GammaLut, GammaLutError> {
    let actual_u64 = u64::try_from(file_size).map_err(|_| GammaLutError::InvalidByteLength {
        expected,
        actual: 0,
    })?;
    let expected_u64 = u64::try_from(expected).unwrap_or(u64::MAX);
    if actual_u64 != expected_u64 {
        return Err(GammaLutError::InvalidByteLength {
            expected,
            actual: usize::try_from(actual_u64).unwrap_or(usize::MAX),
        });
    }

    let file = File::from(fd);
    let mut buf = vec![0_u8; expected];
    let mut offset = 0usize;
    while offset < expected {
        let n = read_at_retry(
            &file,
            &mut buf[offset..],
            u64::try_from(offset).unwrap_or(u64::MAX),
        )?;
        if n == 0 {
            return Err(GammaLutError::InvalidByteLength {
                expected,
                actual: offset,
            });
        }
        offset += n;
    }

    // Probe one byte past `expected` so a concurrently grown memfd cannot slip past `fstat`.
    let mut extra = [0_u8; 1];
    let n = read_at_retry(&file, &mut extra, expected_u64)?;
    if n != 0 {
        return Err(GammaLutError::InvalidByteLength {
            expected,
            actual: expected.saturating_add(n),
        });
    }

    GammaLut::from_bytes(size, &buf)
}

fn read_stream_lut(fd: OwnedFd, size: usize, expected: usize) -> Result<GammaLut, GammaLutError> {
    // Stream descriptor: enforce `O_NONBLOCK` and bounded read of `expected + 1` bytes.
    let flags = fcntl_getfl(&fd).map_err(|err| GammaLutError::Io(err.to_string()))?;
    if !flags.contains(OFlags::NONBLOCK) {
        fcntl_setfl(&fd, flags | OFlags::NONBLOCK)
            .map_err(|err| GammaLutError::Io(err.to_string()))?;
    }

    let mut buf = vec![0_u8; expected + 1];
    let mut total = 0usize;
    while total < buf.len() {
        match rustix_read(&fd, &mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(Errno::INTR) => continue,
            Err(Errno::AGAIN) if total < expected => return Err(GammaLutError::WouldBlock),
            Err(Errno::AGAIN) => break,
            Err(err) => return Err(GammaLutError::Io(err.to_string())),
        }
    }

    if total != expected {
        return Err(GammaLutError::InvalidByteLength {
            expected,
            actual: total,
        });
    }

    GammaLut::from_bytes(size, &buf[..expected])
}

/// Hardware gamma LUT update queued on [`GammaControlState`] for the active backend to apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingGammaUpdate {
    /// Apply a client-uploaded RGB gamma lookup table to the output's CRTC.
    Set(GammaLut),
    /// Restore the output's CRTC gamma table back to identity (and allow Night Light to resume).
    Reset,
}

/// Hardware gamma LUT ownership policy selected by [`resolve_output_color_policy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GammaLutPolicy {
    /// Keep/reset the CRTC gamma LUT at identity.
    Identity,
    /// Program the active `zwlr_gamma_control_v1` client's custom gamma LUT.
    ClientLut,
}

/// Deterministic per-output color pipeline plan produced by [`resolve_output_color_policy`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutputColorPlan {
    /// Target output identifier.
    pub output_id: OutputId,
    /// Hardware CRTC gamma LUT ownership policy.
    pub gamma_lut: GammaLutPolicy,
    /// Hardware DRM CRTC `"CTM"` matrix (`IDENTITY` when yielded, unsupported, or neutral).
    pub ctm_matrix: ColorTransformMatrix,
    /// Optional GPU fragment-shader CTM matrix when Night Light is active without hardware CTM.
    pub shader_ctm: Option<ColorTransformMatrix>,
    /// `true` when GPU shader CTM fallback is active and fullscreen Direct Scanout must bypass.
    pub has_ctm_color_override: bool,
}

/// Pure arbiter coordinating exclusive `zwlr_gamma_control_v1` ownership and built-in Night Light.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColorControlArbiter;

impl ColorControlArbiter {
    /// Resolves the per-output color pipeline plan for `output_id` (SDR convenience wrapper).
    #[must_use]
    pub fn resolve(
        &self,
        output_id: OutputId,
        gamma_owner_active: bool,
        night_light_kelvin: u32,
        hw_ctm_supported: bool,
    ) -> OutputColorPlan {
        resolve_output_color_policy(
            output_id,
            gamma_owner_active,
            night_light_kelvin,
            hw_ctm_supported,
        )
    }

    /// Resolves the per-output color pipeline plan for `output_id`, disabling CRTC CTM and
    /// `GAMMA_LUT` when `hdr_enabled` is `true` so linear BT.2020 Night Light runs in GPU encode.
    #[must_use]
    pub fn resolve_with_hdr(
        &self,
        output_id: OutputId,
        gamma_owner_active: bool,
        night_light_kelvin: u32,
        hw_ctm_supported: bool,
        hdr_enabled: bool,
    ) -> OutputColorPlan {
        resolve_output_color_policy_with_hdr(
            output_id,
            gamma_owner_active,
            night_light_kelvin,
            hw_ctm_supported,
            hdr_enabled,
        )
    }
}

/// Pure arbitration function between external `zwlr_gamma_control_v1` clients and built-in Night
/// Light (SDR path forwarding `hdr_enabled = false`).
#[must_use]
pub fn resolve_output_color_policy(
    output_id: OutputId,
    gamma_owner_active: bool,
    night_light_kelvin: u32,
    hw_ctm_supported: bool,
) -> OutputColorPlan {
    resolve_output_color_policy_with_hdr(
        output_id,
        gamma_owner_active,
        night_light_kelvin,
        hw_ctm_supported,
        false,
    )
}

/// Pure arbitration function between external `zwlr_gamma_control_v1` clients, built-in Night
/// Light, and binary per-output HDR mode.
///
/// Policy contract:
/// - When `hdr_enabled == true`: CRTC `GAMMA_LUT` and `CTM` are strictly disabled (`Identity` /
///   `IDENTITY`) because raw KMS CTM/gamma operate on nonlinear ST 2084 PQ pixels; when Night Light
///   is non-neutral, `shader_ctm = Some(ctm)` and `has_ctm_color_override = true` so Night Light
///   runs in linear BT.2020 inside `HdrOutputEncodePass` and Direct Scanout yields cleanly.
/// - When `gamma_owner_active == true` (and SDR): `gamma_lut = ClientLut`, `ctm_matrix = IDENTITY`,
///   `shader_ctm = None`, `has_ctm_color_override = false`.
/// - When SDR with no gamma owner and non-neutral Kelvin: hardware CTM when supported, else shader
///   fallback.
#[must_use]
pub fn resolve_output_color_policy_with_hdr(
    output_id: OutputId,
    gamma_owner_active: bool,
    night_light_kelvin: u32,
    hw_ctm_supported: bool,
    hdr_enabled: bool,
) -> OutputColorPlan {
    if hdr_enabled {
        let ctm = ColorTransformMatrix::from_kelvin(night_light_kelvin);
        if night_light_kelvin == NEUTRAL_TEMPERATURE_K || ctm.is_identity() {
            return OutputColorPlan {
                output_id,
                gamma_lut: GammaLutPolicy::Identity,
                ctm_matrix: ColorTransformMatrix::IDENTITY,
                shader_ctm: None,
                has_ctm_color_override: false,
            };
        }
        return OutputColorPlan {
            output_id,
            gamma_lut: GammaLutPolicy::Identity,
            ctm_matrix: ColorTransformMatrix::IDENTITY,
            shader_ctm: Some(ctm),
            has_ctm_color_override: true,
        };
    }

    if gamma_owner_active {
        return OutputColorPlan {
            output_id,
            gamma_lut: GammaLutPolicy::ClientLut,
            ctm_matrix: ColorTransformMatrix::IDENTITY,
            shader_ctm: None,
            has_ctm_color_override: false,
        };
    }

    let ctm = ColorTransformMatrix::from_kelvin(night_light_kelvin);
    if night_light_kelvin == NEUTRAL_TEMPERATURE_K || ctm.is_identity() {
        return OutputColorPlan {
            output_id,
            gamma_lut: GammaLutPolicy::Identity,
            ctm_matrix: ColorTransformMatrix::IDENTITY,
            shader_ctm: None,
            has_ctm_color_override: false,
        };
    }

    if hw_ctm_supported {
        OutputColorPlan {
            output_id,
            gamma_lut: GammaLutPolicy::Identity,
            ctm_matrix: ctm,
            shader_ctm: None,
            has_ctm_color_override: false,
        }
    } else {
        OutputColorPlan {
            output_id,
            gamma_lut: GammaLutPolicy::Identity,
            ctm_matrix: ColorTransformMatrix::IDENTITY,
            shader_ctm: Some(ctm),
            has_ctm_color_override: true,
        }
    }
}

#[derive(Debug)]
struct ActiveGammaOwner {
    id: GammaControlId,
    resource: ZwlrGammaControlV1,
    applied_lut: Option<GammaLut>,
}

#[derive(Clone, Copy, Debug)]
struct GammaControlRecord {
    output_id: Option<OutputId>,
    gamma_size: usize,
    inert: bool,
}

/// Compositor-side server state for `zwlr_gamma_control_v1`.
#[derive(Debug)]
pub struct GammaControlState {
    next_id: u64,
    default_gamma_size: u32,
    output_gamma_sizes: BTreeMap<OutputId, u32>,
    output_hdr_active: BTreeSet<OutputId>,
    active_owners: BTreeMap<OutputId, ActiveGammaOwner>,
    controls: HashMap<GammaControlId, GammaControlRecord>,
    pending_updates: BTreeMap<OutputId, PendingGammaUpdate>,
    night_light_resume_needed: BTreeSet<OutputId>,
}

impl Default for GammaControlState {
    fn default() -> Self {
        Self::new()
    }
}

impl GammaControlState {
    /// Creates a new [`GammaControlState`] advertising [`DEFAULT_GAMMA_LUT_SIZE`] (`256`) for
    /// outputs without an explicit hardware CRTC `GAMMA_LUT_SIZE` override.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_id: 1,
            default_gamma_size: DEFAULT_GAMMA_LUT_SIZE,
            output_gamma_sizes: BTreeMap::new(),
            output_hdr_active: BTreeSet::new(),
            active_owners: BTreeMap::new(),
            controls: HashMap::new(),
            pending_updates: BTreeMap::new(),
            night_light_resume_needed: BTreeSet::new(),
        }
    }

    /// Marks whether output `output_id` is currently running in binary HDR mode.
    ///
    /// When `active` is `true`, revokes any active `zwlr_gamma_control_v1` owner (emitting
    /// `failed`, queueing [`PendingGammaUpdate::Reset`], and preserving hardware `gamma_size`).
    /// Returns `true` if an active owner was revoked.
    pub fn set_output_hdr_active(&mut self, output_id: OutputId, active: bool) -> bool {
        if active {
            self.output_hdr_active.insert(output_id);
            self.revoke_owner(output_id)
        } else {
            self.output_hdr_active.remove(&output_id);
            false
        }
    }

    /// Returns `true` when `output_id` currently runs in binary HDR mode (gamma control disabled).
    #[must_use]
    pub fn is_output_hdr_active(&self, output_id: OutputId) -> bool {
        self.output_hdr_active.contains(&output_id)
    }

    /// Sets the hardware gamma LUT ramp length for `output_id` (`0` marks gamma control as
    /// unsupported on that output, causing `get_gamma_control` to immediately emit `failed`).
    ///
    /// Revokes the active `zwlr_gamma_control_v1` owner (sending `failed`, queueing
    /// [`PendingGammaUpdate::Reset`], and marking Night Light resume needed) whenever `gamma_size`
    /// is unsupported (`0` or `> MAX_GAMMA_LUT_SIZE`) or differs from the ramp size previously
    /// advertised to that owner. Returns `true` if an active owner was revoked.
    pub fn set_output_gamma_size(&mut self, output_id: OutputId, gamma_size: u32) -> bool {
        self.output_gamma_sizes.insert(output_id, gamma_size);
        let new_size = usize::try_from(gamma_size).unwrap_or(usize::MAX);
        let unsupported = new_size == 0 || new_size > MAX_GAMMA_LUT_SIZE;
        let owner_size_mismatch = self
            .active_owners
            .get(&output_id)
            .and_then(|owner| self.controls.get(&owner.id))
            .is_some_and(|rec| rec.gamma_size != new_size);
        if unsupported || owner_size_mismatch {
            return self.revoke_owner(output_id);
        }
        false
    }

    /// Returns the advertised gamma ramp length for `output_id`.
    #[must_use]
    pub fn gamma_size_for(&self, output_id: OutputId) -> u32 {
        self.output_gamma_sizes
            .get(&output_id)
            .copied()
            .unwrap_or(self.default_gamma_size)
    }

    /// Returns `true` if a live `zwlr_gamma_control_v1` client currently holds exclusive gamma
    /// ownership on `output_id`.
    #[must_use]
    pub fn has_owner(&self, output_id: OutputId) -> bool {
        self.active_owners.contains_key(&output_id)
    }

    /// Returns `true` if an active `zwlr_gamma_control_v1` owner has uploaded a custom gamma LUT
    /// on `output_id`.
    #[must_use]
    pub fn has_active_lut(&self, output_id: OutputId) -> bool {
        self.active_owners
            .get(&output_id)
            .is_some_and(|owner| owner.applied_lut.is_some())
    }

    /// Returns the most recently uploaded client [`GammaLut`] for `output_id`, if any.
    #[must_use]
    pub fn active_lut(&self, output_id: OutputId) -> Option<&GammaLut> {
        self.active_owners
            .get(&output_id)
            .and_then(|owner| owner.applied_lut.as_ref())
    }

    /// Drains all queued [`PendingGammaUpdate`]s across all outputs.
    #[must_use]
    pub fn take_pending_updates(&mut self) -> BTreeMap<OutputId, PendingGammaUpdate> {
        std::mem::take(&mut self.pending_updates)
    }

    /// Drains the queued [`PendingGammaUpdate`] for a single `output_id`, if any.
    #[must_use]
    pub fn take_pending_update_for(&mut self, output_id: OutputId) -> Option<PendingGammaUpdate> {
        self.pending_updates.remove(&output_id)
    }

    /// Returns `true` if any output released gamma ownership and requires Night Light re-evaluation.
    #[must_use]
    pub fn is_night_light_resume_needed(&self) -> bool {
        !self.night_light_resume_needed.is_empty()
    }

    /// Drains the ordered list of [`OutputId`]s whose Night Light policy should be re-evaluated
    /// after releasing `zwlr_gamma_control_v1` control.
    #[must_use]
    pub fn take_night_light_resume_needed(&mut self) -> Vec<OutputId> {
        std::mem::take(&mut self.night_light_resume_needed)
            .into_iter()
            .collect()
    }

    /// Handles an output being disabled: revokes any active exclusive gamma owner (sending
    /// `failed`), queues [`PendingGammaUpdate::Reset`], and marks Night Light resume needed.
    ///
    /// Returns `true` if an active owner was revoked.
    pub fn handle_output_disabled(&mut self, output_id: OutputId) -> bool {
        self.output_hdr_active.remove(&output_id);
        self.revoke_owner(output_id)
    }

    /// Handles an output being removed/unplugged: revokes any active owner and forgets its
    /// configured hardware gamma size and HDR active state.
    ///
    /// Returns `true` if an active owner was revoked.
    pub fn handle_output_removed(&mut self, output_id: OutputId) -> bool {
        self.output_hdr_active.remove(&output_id);
        self.output_gamma_sizes.remove(&output_id);
        self.revoke_owner(output_id)
    }

    fn allocate_id(&mut self) -> GammaControlId {
        let id = GammaControlId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn revoke_owner(&mut self, output_id: OutputId) -> bool {
        let Some(owner) = self.active_owners.remove(&output_id) else {
            return false;
        };
        if let Some(rec) = self.controls.get_mut(&owner.id) {
            rec.inert = true;
            rec.output_id = None;
        }
        owner.resource.failed();
        self.pending_updates
            .insert(output_id, PendingGammaUpdate::Reset);
        self.night_light_resume_needed.insert(output_id);
        true
    }
}

fn release_gamma_control(state: &mut KylverState, control_id: GammaControlId) {
    let Some(record) = state.gamma_control.controls.remove(&control_id) else {
        return;
    };
    let Some(output_id) = record.output_id else {
        return;
    };
    if record.inert {
        return;
    }

    let is_owner = state
        .gamma_control
        .active_owners
        .get(&output_id)
        .is_some_and(|owner| owner.id == control_id);
    if !is_owner {
        return;
    }

    state.gamma_control.active_owners.remove(&output_id);
    if let Some(managed) = state.outputs.get_mut(output_id) {
        managed.info.gamma_controlled = false;
    }
    state
        .gamma_control
        .pending_updates
        .insert(output_id, PendingGammaUpdate::Reset);
    state
        .gamma_control
        .night_light_resume_needed
        .insert(output_id);
    state.push_shell_state_snapshot();
    state.needs_redraw = true;
    debug!(
        ?output_id,
        "released zwlr_gamma_control_v1 ownership; queued gamma reset and Night Light resume"
    );
}

// ============================================================================
// Standard `zwlr_gamma_control_manager_v1` (v1) Wayland Global & Dispatch
// ============================================================================

impl GlobalDispatch<ZwlrGammaControlManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrGammaControlManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::security_context::can_view_privileged_desktop(&client)
    }
}

impl Dispatch<ZwlrGammaControlManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrGammaControlManagerV1,
        request: zwlr_gamma_control_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_gamma_control_manager_v1::Request::GetGammaControl { id, output } => {
                let control_id = state.gamma_control.allocate_id();
                let control_res = data_init.init(id, control_id);

                let target = state
                    .outputs
                    .output_by_resource(&output)
                    .filter(|managed| managed.is_independent())
                    .map(|managed| managed.id);

                state
                    .gamma_control
                    .register_control(control_id, control_res, target);
            }
            zwlr_gamma_control_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl GammaControlState {
    fn reject_control(&mut self, control_id: GammaControlId, control_res: &ZwlrGammaControlV1) {
        self.controls.insert(
            control_id,
            GammaControlRecord {
                output_id: None,
                gamma_size: 0,
                inert: true,
            },
        );
        control_res.failed();
    }

    fn register_control(
        &mut self,
        control_id: GammaControlId,
        control_res: ZwlrGammaControlV1,
        target: Option<OutputId>,
    ) {
        let Some(output_id) = target else {
            return self.reject_control(control_id, &control_res);
        };

        let gamma_size_u32 = self.gamma_size_for(output_id);
        let gamma_size = usize::try_from(gamma_size_u32).unwrap_or(usize::MAX);
        let unsupported = gamma_size == 0 || gamma_size > MAX_GAMMA_LUT_SIZE;
        let hdr_active = self.output_hdr_active.contains(&output_id);
        let already_owned = self.active_owners.contains_key(&output_id);

        if unsupported || hdr_active || already_owned {
            debug!(
                ?output_id,
                gamma_size_u32,
                hdr_active,
                already_owned,
                "rejecting zwlr_gamma_control_v1 request with failed event"
            );
            return self.reject_control(control_id, &control_res);
        }

        self.controls.insert(
            control_id,
            GammaControlRecord {
                output_id: Some(output_id),
                gamma_size,
                inert: false,
            },
        );
        self.active_owners.insert(
            output_id,
            ActiveGammaOwner {
                id: control_id,
                resource: control_res.clone(),
                applied_lut: None,
            },
        );
        control_res.gamma_size(gamma_size_u32);
        debug!(
            ?output_id,
            gamma_size_u32, "granted exclusive zwlr_gamma_control_v1 ownership"
        );
    }

    fn upload_target(&self, id: GammaControlId) -> Option<(OutputId, usize)> {
        let record = self.controls.get(&id)?;
        if record.inert {
            return None;
        }
        let output_id = record.output_id?;
        let owner = self.active_owners.get(&output_id)?;
        (owner.id == id).then_some((output_id, record.gamma_size))
    }
}

impl Dispatch<ZwlrGammaControlV1, GammaControlId> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrGammaControlV1,
        request: zwlr_gamma_control_v1::Request,
        control_id: &GammaControlId,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_gamma_control_v1::Request::SetGamma { fd } => {
                let Some((output_id, gamma_size)) = state.gamma_control.upload_target(*control_id)
                else {
                    return;
                };

                match read_gamma_lut_from_fd(fd, gamma_size) {
                    Ok(lut) => {
                        if let Some(owner) = state.gamma_control.active_owners.get_mut(&output_id) {
                            owner.applied_lut = Some(lut.clone());
                        }
                        if let Some(managed) = state.outputs.get_mut(output_id) {
                            managed.info.gamma_controlled = true;
                        }
                        state
                            .gamma_control
                            .pending_updates
                            .insert(output_id, PendingGammaUpdate::Set(lut));
                        state
                            .gamma_control
                            .night_light_resume_needed
                            .remove(&output_id);
                        state.push_shell_state_snapshot();
                        state.needs_redraw = true;
                        debug!(
                            ?output_id,
                            size = gamma_size,
                            "accepted zwlr_gamma_control_v1 LUT update"
                        );
                    }
                    Err(err) => {
                        warn!(
                            ?output_id,
                            error = %err,
                            "rejecting malformed zwlr_gamma_control_v1 set_gamma payload"
                        );
                        resource.post_error(GammaControlError::InvalidGamma, err.to_string());
                    }
                }
            }
            zwlr_gamma_control_v1::Request::Destroy => {
                release_gamma_control(state, *control_id);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        _resource: &ZwlrGammaControlV1,
        control_id: &GammaControlId,
    ) {
        release_gamma_control(state, *control_id);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::CString,
        fs::File,
        io::Write,
        os::{
            fd::{AsRawFd, OwnedFd},
            unix::net::UnixStream,
        },
        sync::{Arc, Mutex},
    };

    use kylver_core::{OutputId, Size};
    use rustix::fs::{MemfdFlags, memfd_create};
    use smithay::reexports::{
        wayland_protocols_wlr::gamma_control::v1::server::{
            zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1 as ServerGammaMgr,
            zwlr_gamma_control_v1::ZwlrGammaControlV1 as ServerGammaCtrl,
        },
        wayland_server::{Display, Resource},
    };
    use wayland_client::backend::protocol::{Argument, Message};
    use wayland_client::{
        Connection, Dispatch, Proxy, QueueHandle,
        backend::{Backend, ObjectData, ObjectId as ClientObjectId},
        protocol::{wl_output as c_wl_output, wl_registry},
    };

    use super::{
        ColorControlArbiter, DEFAULT_GAMMA_LUT_SIZE, DRM_COLOR_LUT_ENTRY_BYTES, GammaLut,
        GammaLutError, GammaLutPolicy, MAX_GAMMA_LUT_SIZE, OutputColorPlan, PendingGammaUpdate,
        read_gamma_lut_from_fd, resolve_output_color_policy,
    };
    use crate::{
        ctm::{ColorTransformMatrix, NEUTRAL_TEMPERATURE_K},
        state::{ClientState, KylverState},
    };

    fn make_memfd_with_bytes(name: &str, bytes: &[u8]) -> OwnedFd {
        let fd = memfd_create(name, MemfdFlags::CLOEXEC).expect("memfd_create");
        let mut file = File::from(fd);
        file.write_all(bytes).expect("write memfd");
        // Intentionally do NOT seek back to 0 to verify offset-independent `pread` handling.
        OwnedFd::from(file)
    }

    #[test]
    fn gamma_lut_identity_and_drm_blob_encoding() {
        let lut = GammaLut::identity(256);
        assert_eq!(lut.size, 256);
        for channel in [&lut.red, &lut.green, &lut.blue] {
            assert_eq!(channel.len(), 256);
        }
        for (index, expected) in [(0, 0), (1, 257), (128, 128 * 257), (255, u16::MAX)] {
            assert_eq!(lut.red[index], expected);
        }
        assert_eq!(lut.green, lut.red);
        assert_eq!(lut.blue, lut.red);

        let blob = lut.to_drm_lut_blob();
        assert_eq!(blob.len(), 256 * DRM_COLOR_LUT_ENTRY_BYTES);
        // Entry 0: (0, 0, 0, 0)
        assert_eq!(&blob[0..8], &[0, 0, 0, 0, 0, 0, 0, 0]);
        // Entry 255: (0xFFFF, 0xFFFF, 0xFFFF, 0x0000)
        let last = 255 * 8;
        assert_eq!(
            &blob[last..last + 8],
            &[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00]
        );

        // Edge sizes: 0 and 1.
        let empty = GammaLut::identity(0);
        assert!(empty.to_drm_lut_blob().is_empty());
        let single = GammaLut::identity(1);
        assert_eq!(single.red, vec![u16::MAX]);
        assert_eq!(single.to_drm_lut_blob().len(), 8);
    }

    #[test]
    fn read_gamma_lut_validates_exact_length_and_safety_bounds() {
        let expected = GammaLut::identity(16);
        let mut raw = Vec::with_capacity(16 * 6);
        for &v in &expected.red {
            raw.extend_from_slice(&v.to_ne_bytes());
        }
        for &v in &expected.green {
            raw.extend_from_slice(&v.to_ne_bytes());
        }
        for &v in &expected.blue {
            raw.extend_from_slice(&v.to_ne_bytes());
        }

        // Exact match succeeds even without rewinding fd cursor.
        let ok_fd = make_memfd_with_bytes("gamma-ok", &raw);
        let parsed = read_gamma_lut_from_fd(ok_fd, 16).expect("valid gamma memfd");
        assert_eq!(parsed, expected);

        // Short payload rejected.
        let short_fd = make_memfd_with_bytes("gamma-short", &raw[..raw.len() - 2]);
        assert!(matches!(
            read_gamma_lut_from_fd(short_fd, 16),
            Err(GammaLutError::InvalidByteLength {
                expected: 96,
                actual: 94
            })
        ));

        // Oversized payload rejected.
        let mut oversized = raw.clone();
        oversized.extend_from_slice(&[0, 0]);
        let over_fd = make_memfd_with_bytes("gamma-over", &oversized);
        assert!(matches!(
            read_gamma_lut_from_fd(over_fd, 16),
            Err(GammaLutError::InvalidByteLength {
                expected: 96,
                actual: 98
            })
        ));

        // Size above MAX_GAMMA_LUT_SIZE rejected before reading.
        let cap_fd = make_memfd_with_bytes("gamma-cap", &[]);
        assert!(matches!(
            read_gamma_lut_from_fd(cap_fd, MAX_GAMMA_LUT_SIZE + 1),
            Err(GammaLutError::InvalidSize { .. })
        ));
    }

    fn assert_no_shader(plan: OutputColorPlan) {
        assert_eq!(plan.shader_ctm, None);
        assert!(!plan.has_ctm_color_override);
    }

    fn assert_yielded(plan: OutputColorPlan) {
        assert_eq!(plan.gamma_lut, GammaLutPolicy::ClientLut);
        assert_eq!(plan.ctm_matrix, ColorTransformMatrix::IDENTITY);
        assert_no_shader(plan);
    }

    #[test]
    fn color_control_arbiter_matches_gamma_and_night_light_policy_contract() {
        let arbiter = ColorControlArbiter;
        let out = OutputId(1);
        let warm = ColorTransformMatrix::from_kelvin(3400);

        // 1. External gamma owner active -> Night Light yields regardless of Kelvin/hw CTM.
        let plan_gamma_hw = arbiter.resolve(out, true, 3400, true);
        assert_eq!(plan_gamma_hw.output_id, out);
        assert_yielded(plan_gamma_hw);

        let plan_gamma_sw = resolve_output_color_policy(out, true, 3400, false);
        assert_eq!(plan_gamma_sw, plan_gamma_hw);

        // 2. No gamma owner + Night Light active + HW CTM supported -> HW CTM, zero Direct Scanout bypass.
        let plan_hw = resolve_output_color_policy(out, false, 3400, true);
        assert_eq!(plan_hw.gamma_lut, GammaLutPolicy::Identity);
        assert_eq!(plan_hw.ctm_matrix, warm);
        assert_no_shader(plan_hw);

        // 3. No gamma owner + Night Light active + no HW CTM -> shader CTM fallback + bypass flag.
        let plan_sw = resolve_output_color_policy(out, false, 3400, false);
        assert_eq!(plan_sw.gamma_lut, GammaLutPolicy::Identity);
        assert_eq!(plan_sw.ctm_matrix, ColorTransformMatrix::IDENTITY);
        assert_shader_override(plan_sw, warm);

        // 4. Neutral 6500K + no gamma owner -> both identity, no override.
        let plan_neutral = resolve_output_color_policy(out, false, NEUTRAL_TEMPERATURE_K, false);
        assert_eq!(plan_neutral.gamma_lut, GammaLutPolicy::Identity);
        assert_eq!(plan_neutral.ctm_matrix, ColorTransformMatrix::IDENTITY);
        assert_no_shader(plan_neutral);
    }

    fn assert_shader_override(plan: OutputColorPlan, warm: ColorTransformMatrix) {
        assert_eq!(plan.shader_ctm, Some(warm));
        assert!(plan.has_ctm_color_override);
    }

    #[derive(Default)]
    struct GammaCtrlLog {
        gamma_size: Option<u32>,
        failed: bool,
    }

    struct GammaCtrlObjData(Arc<Mutex<GammaCtrlLog>>);

    impl ObjectData for GammaCtrlObjData {
        fn event(
            self: Arc<Self>,
            _backend: &Backend,
            msg: Message<ClientObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            let mut log = self.0.lock().expect("lock gamma log");
            match msg.opcode {
                0 => {
                    if let [Argument::Uint(size)] = msg.args.as_slice() {
                        log.gamma_size = Some(*size);
                    }
                }
                1 => {
                    log.failed = true;
                }
                _ => {}
            }
            None
        }

        fn destroyed(&self, _: ClientObjectId) {}
    }

    struct NoopObjData;
    impl ObjectData for NoopObjData {
        fn event(
            self: Arc<Self>,
            _: &Backend,
            _: Message<ClientObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            None
        }
        fn destroyed(&self, _: ClientObjectId) {}
    }

    #[derive(Default)]
    struct GammaTestClient {
        output: Option<c_wl_output::WlOutput>,
        gamma_mgr_global: Option<(u32, u32)>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for GammaTestClient {
        fn event(
            s: &mut Self,
            reg: &wl_registry::WlRegistry,
            ev: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = ev
            {
                match interface.as_str() {
                    "wl_output" if s.output.is_none() => {
                        s.output = Some(reg.bind(name, version.min(4), qh, ()));
                    }
                    "zwlr_gamma_control_manager_v1" => {
                        s.gamma_mgr_global = Some((name, version.min(1)));
                    }
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<c_wl_output::WlOutput, ()> for GammaTestClient {
        fn event(
            _: &mut Self,
            _: &c_wl_output::WlOutput,
            _: c_wl_output::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    struct ClientHarness {
        conn: Connection,
        queue: wayland_client::EventQueue<GammaTestClient>,
        state: GammaTestClient,
        registry: wl_registry::WlRegistry,
    }

    impl ClientHarness {
        fn connect(display: &mut Display<KylverState>) -> Self {
            let (server_sock, client_sock) = UnixStream::pair().expect("unix socket pair");
            display
                .handle()
                .insert_client(server_sock, Arc::new(ClientState::default()))
                .expect("insert wayland client");
            let conn = Connection::from_socket(client_sock).expect("connect client");
            let queue = conn.new_event_queue::<GammaTestClient>();
            let qh = queue.handle();
            let registry = conn.display().get_registry(&qh, ());
            Self {
                conn,
                queue,
                state: GammaTestClient::default(),
                registry,
            }
        }

        fn pump(&mut self, display: &mut Display<KylverState>, comp: &mut KylverState) {
            for _ in 0..6 {
                let _ = self.conn.flush();
                display.dispatch_clients(comp).expect("server dispatch");
                display.flush_clients().expect("server flush");
                if let Some(guard) = self.conn.prepare_read() {
                    let _ = guard.read();
                }
                self.queue
                    .dispatch_pending(&mut self.state)
                    .expect("client dispatch");
            }
        }

        fn bind_gamma_manager(&self) -> ClientObjectId {
            let (name, ver) = self
                .state
                .gamma_mgr_global
                .expect("zwlr_gamma_control_manager_v1 global advertised");
            self.conn
                .backend()
                .send_request(
                    Message {
                        sender_id: self.registry.id(),
                        opcode: 0,
                        args: [
                            Argument::Uint(name),
                            Argument::Str(Some(Box::new(
                                CString::new("zwlr_gamma_control_manager_v1").expect("cstring"),
                            ))),
                            Argument::Uint(ver),
                            Argument::NewId(ClientObjectId::null()),
                        ]
                        .into_iter()
                        .collect(),
                    },
                    Some(Arc::new(NoopObjData)),
                    Some((ServerGammaMgr::interface(), ver)),
                )
                .expect("bind zwlr_gamma_control_manager_v1")
        }

        fn get_gamma_control(
            &self,
            mgr_id: ClientObjectId,
        ) -> (ClientObjectId, Arc<Mutex<GammaCtrlLog>>) {
            let output = self.state.output.as_ref().expect("wl_output bound");
            let log = Arc::new(Mutex::new(GammaCtrlLog::default()));
            let ctrl_id = self
                .conn
                .backend()
                .send_request(
                    Message {
                        sender_id: mgr_id,
                        opcode: 0, // get_gamma_control(id, output)
                        args: [
                            Argument::NewId(ClientObjectId::null()),
                            Argument::Object(output.id()),
                        ]
                        .into_iter()
                        .collect(),
                    },
                    Some(Arc::new(GammaCtrlObjData(Arc::clone(&log)))),
                    Some((ServerGammaCtrl::interface(), 1)),
                )
                .expect("get_gamma_control");
            (ctrl_id, log)
        }
    }

    fn gamma_display(name: &str) -> (Display<KylverState>, KylverState, OutputId) {
        let display: Display<KylverState> = Display::new().expect("display");
        let comp = KylverState::new(
            display.handle(),
            name.to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        let out_id = comp.primary_output().expect("primary output").id;
        (display, comp, out_id)
    }

    #[test]
    fn wayland_gamma_control_exclusive_ownership_lut_upload_night_light_yield_and_reset() {
        let (mut display, mut comp, out_id) = gamma_display("kylver-gamma-wire-test");
        let mut c1 = ClientHarness::connect(&mut display);
        let mut c2 = ClientHarness::connect(&mut display);
        c1.pump(&mut display, &mut comp);
        c2.pump(&mut display, &mut comp);

        let mgr1 = c1.bind_gamma_manager();
        let (ctrl1, log1) = c1.get_gamma_control(mgr1);
        c1.pump(&mut display, &mut comp);

        assert_eq!(
            log1.lock().expect("lock").gamma_size,
            Some(DEFAULT_GAMMA_LUT_SIZE)
        );
        assert!(!log1.lock().expect("lock").failed);

        // Second competing client must immediately receive `failed`!
        let mgr2 = c2.bind_gamma_manager();
        let (_ctrl2, log2) = c2.get_gamma_control(mgr2);
        c2.pump(&mut display, &mut comp);
        assert!(
            log2.lock().expect("lock").failed,
            "second competing gamma control client must receive failed"
        );
        assert_eq!(log2.lock().expect("lock").gamma_size, None);

        // First client uploads a valid warm RGB ramp via memfd.
        let expected_lut = warm_ramp();
        let fd = c1.send_lut(ctrl1.clone(), "gamma-ramp", &expected_lut);
        c1.pump(&mut display, &mut comp);
        drop(fd);

        assert_eq!(
            comp.take_pending_gamma_update_for(out_id),
            Some(PendingGammaUpdate::Set(expected_lut))
        );
        assert!(snapshot_gamma_controlled(&comp, "output in snapshot"));
        assert_yielded(comp.resolve_output_color_policy(out_id, 3400, true));

        c1.destroy_control(ctrl1);
        c1.pump(&mut display, &mut comp);
        assert!(!comp.gamma_control.has_owner(out_id));
        assert_reset_and_resume(&mut comp, out_id);
        assert!(!snapshot_gamma_controlled(&comp, "output in snapshot"));
        let resumed = comp.resolve_output_color_policy(out_id, 3400, true);
        assert_eq!(resumed.gamma_lut, GammaLutPolicy::Identity);
        assert_eq!(resumed.ctm_matrix, ColorTransformMatrix::from_kelvin(3400));
        assert!(!resumed.has_ctm_color_override);
    }

    fn warm_ramp() -> GammaLut {
        let size = DEFAULT_GAMMA_LUT_SIZE as usize;
        let mut red = Vec::with_capacity(size);
        let mut green = Vec::with_capacity(size);
        let mut blue = Vec::with_capacity(size);
        for i in 0..size {
            let base = u16::try_from(i * 257).unwrap_or(u16::MAX);
            red.push(base);
            green.push(base / 2);
            blue.push(base / 4);
        }
        GammaLut {
            size,
            red,
            green,
            blue,
        }
    }

    impl ClientHarness {
        fn send_lut(&self, control: ClientObjectId, name: &str, lut: &GammaLut) -> OwnedFd {
            let mut raw = Vec::with_capacity(lut.size * 6);
            for &v in lut.red.iter().chain(&lut.green).chain(&lut.blue) {
                raw.extend_from_slice(&v.to_ne_bytes());
            }
            let fd = make_memfd_with_bytes(name, &raw);
            let _ = self
                .conn
                .backend()
                .send_request(
                    Message {
                        sender_id: control,
                        opcode: 0, // set_gamma(fd)
                        args: [Argument::Fd(fd.as_raw_fd())].into_iter().collect(),
                    },
                    None,
                    None,
                )
                .expect("send set_gamma");
            fd
        }

        fn destroy_control(&self, control: ClientObjectId) {
            let _ = self
                .conn
                .backend()
                .send_request(
                    Message {
                        sender_id: control,
                        opcode: 1, // destroy
                        args: Default::default(),
                    },
                    None,
                    None,
                )
                .expect("send destroy");
        }
    }

    fn assert_reset_and_resume(comp: &mut KylverState, out_id: OutputId) {
        assert_eq!(
            comp.take_pending_gamma_update_for(out_id),
            Some(PendingGammaUpdate::Reset)
        );
        assert_eq!(
            comp.gamma_control.take_night_light_resume_needed(),
            vec![out_id]
        );
    }

    fn snapshot_gamma_controlled(comp: &KylverState, message: &str) -> bool {
        comp.compositor_snapshot()
            .outputs
            .iter()
            .find(|o| o.name == "kylver-0")
            .expect(message)
            .gamma_controlled
    }

    #[test]
    fn wayland_gamma_control_rejects_zero_gamma_size_and_malformed_payload() {
        let (mut display, mut comp, out_id) = gamma_display("kylver-gamma-err-test");

        // 1. Output with gamma_size == 0 receives `failed`.
        comp.gamma_control.set_output_gamma_size(out_id, 0);
        let mut c1 = ClientHarness::connect(&mut display);
        c1.pump(&mut display, &mut comp);
        let mgr1 = c1.bind_gamma_manager();
        let (_ctrl1, log1) = c1.get_gamma_control(mgr1);
        c1.pump(&mut display, &mut comp);
        assert!(log1.lock().expect("lock").failed);

        // 2. Restore gamma_size and send truncated payload -> protocol error InvalidGamma disconnects client
        //    and releases ownership cleanly.
        comp.gamma_control.set_output_gamma_size(out_id, 64);
        let mut c2 = ClientHarness::connect(&mut display);
        c2.pump(&mut display, &mut comp);
        let mgr2 = c2.bind_gamma_manager();
        let (ctrl2, log2) = c2.get_gamma_control(mgr2);
        c2.pump(&mut display, &mut comp);
        assert_eq!(log2.lock().expect("lock").gamma_size, Some(64));

        let bad_fd = make_memfd_with_bytes("gamma-bad", &[1, 2, 3, 4]);
        let _ = c2
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: ctrl2,
                    opcode: 0, // set_gamma
                    args: [Argument::Fd(bad_fd.as_raw_fd())].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("send bad set_gamma");
        let _ = c2.conn.flush();
        drop(bad_fd);
        display.dispatch_clients(&mut comp).expect("dispatch");
        display.flush_clients().expect("flush");
        if let Some(guard) = c2.conn.prepare_read() {
            let _ = guard.read();
        }
        assert!(
            c2.conn.protocol_error().is_some(),
            "malformed set_gamma must trigger protocol error InvalidGamma"
        );
    }

    #[test]
    fn read_gamma_lut_returns_would_block_on_empty_pipe() {
        let (read_end, _write_end) = smithay::reexports::rustix::pipe::pipe().expect("pipe");
        assert_eq!(
            read_gamma_lut_from_fd(read_end, 16),
            Err(GammaLutError::WouldBlock)
        );
    }

    #[test]
    fn wayland_gamma_control_releases_on_disconnect_and_revokes_on_output_disable() {
        let (mut display, mut comp, out1) = gamma_display("kylver-gamma-lifecycle-test");
        let out2 = comp.add_output(kylver_protocol::ipc::OutputSummary {
            name: "DP-2".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            x: 1920,
            y: 0,
            enabled: true,
            ..kylver_protocol::ipc::OutputSummary::default()
        });

        // 1. Client acquires control on out1, uploads a valid LUT, then disconnects abruptly.
        let mut c1 = ClientHarness::connect(&mut display);
        c1.pump(&mut display, &mut comp);
        let mgr1 = c1.bind_gamma_manager();
        let (ctrl1, _log1) = c1.get_gamma_control(mgr1);
        c1.pump(&mut display, &mut comp);

        let lut = GammaLut::identity(DEFAULT_GAMMA_LUT_SIZE as usize);
        let fd = c1.send_lut(ctrl1, "gamma-drop", &lut);
        c1.pump(&mut display, &mut comp);
        drop(fd);
        assert!(comp.gamma_control.has_active_lut(out1));
        let _ = comp.take_pending_gamma_updates();

        // Drop client without sending destroy -> server releases ownership and queues Reset.
        drop(c1);
        for _ in 0..4 {
            display.dispatch_clients(&mut comp).expect("dispatch");
            display.flush_clients().expect("flush");
        }
        assert!(!comp.gamma_control.has_owner(out1));
        assert_eq!(
            comp.take_pending_gamma_update_for(out1),
            Some(PendingGammaUpdate::Reset)
        );
        assert!(comp.gamma_control.is_night_light_resume_needed());
        let _ = comp.gamma_control.take_night_light_resume_needed();

        // 2. Client acquires control, then out1 is disabled (while out2 stays active) -> client gets `failed`.
        let mut c2 = ClientHarness::connect(&mut display);
        c2.pump(&mut display, &mut comp);
        let mgr2 = c2.bind_gamma_manager();
        let (_ctrl2, log2) = c2.get_gamma_control(mgr2);
        c2.pump(&mut display, &mut comp);
        assert!(comp.gamma_control.has_owner(out1));
        assert!(!log2.lock().expect("lock").failed);

        let mut disabled_out1 = comp.outputs.get(out1).expect("out1").info.clone();
        disabled_out1.enabled = false;
        comp.reconfigure_output(out1, disabled_out1)
            .expect("disable out1");
        c2.pump(&mut display, &mut comp);

        assert!(
            log2.lock().expect("lock").failed,
            "disabling an output must send failed to its active gamma owner"
        );
        assert_released(&mut comp, out1);
        assert!(comp.outputs.get(out2).expect("out2").enabled);
    }

    fn assert_released(comp: &mut KylverState, output: OutputId) {
        assert!(!comp.gamma_control.has_owner(output));
        assert_eq!(
            comp.take_pending_gamma_update_for(output),
            Some(PendingGammaUpdate::Reset)
        );
    }

    #[test]
    fn read_gamma_lut_rejects_character_device_and_directory_fds_immediately() {
        // `/dev/zero` is an infinite CharacterDevice and must be rejected before fcntl/read.
        let dev_zero = File::open("/dev/zero").expect("open /dev/zero");
        assert_eq!(
            read_gamma_lut_from_fd(OwnedFd::from(dev_zero), 256),
            Err(GammaLutError::UnsupportedFileType)
        );

        // A directory FD must also be rejected immediately with UnsupportedFileType.
        let dir = File::open("/tmp").expect("open /tmp directory");
        assert_eq!(
            read_gamma_lut_from_fd(OwnedFd::from(dir), 256),
            Err(GammaLutError::UnsupportedFileType)
        );
    }

    #[test]
    fn wayland_gamma_control_revokes_owner_when_gamma_size_changes() {
        let (mut display, mut comp, out_id) = gamma_display("kylver-gamma-resize-test");

        let mut c1 = ClientHarness::connect(&mut display);
        c1.pump(&mut display, &mut comp);
        let mgr1 = c1.bind_gamma_manager();
        let (ctrl1, log1) = c1.get_gamma_control(mgr1);
        c1.pump(&mut display, &mut comp);
        assert_eq!(
            log1.lock().expect("lock").gamma_size,
            Some(DEFAULT_GAMMA_LUT_SIZE)
        );

        // Upload a valid 256-entry LUT so `gamma_controlled` is `true`.
        let lut = GammaLut::identity(DEFAULT_GAMMA_LUT_SIZE as usize);
        let fd = c1.send_lut(ctrl1, "gamma-256", &lut);
        c1.pump(&mut display, &mut comp);
        drop(fd);

        assert!(comp.outputs.get(out_id).expect("out").info.gamma_controlled);
        let _ = comp.take_pending_gamma_updates();

        // Changing hardware gamma size from 256 -> 1024 must revoke the active 256-entry owner.
        comp.set_output_gamma_size(out_id, 1024);
        c1.pump(&mut display, &mut comp);

        assert!(
            log1.lock().expect("lock").failed,
            "gamma_size change 256 -> 1024 must send failed to active owner"
        );
        assert!(!comp.gamma_control.has_owner(out_id));
        assert!(
            !comp.outputs.get(out_id).expect("out").info.gamma_controlled,
            "gamma_controlled must be cleared on revocation"
        );
        let controlled = snapshot_gamma_controlled(&comp, "snapshot output");
        assert!(!controlled);
        assert_reset_and_resume(&mut comp, out_id);

        // A new client immediately receives the updated 1024 gamma_size.
        let mut c2 = ClientHarness::connect(&mut display);
        c2.pump(&mut display, &mut comp);
        let mgr2 = c2.bind_gamma_manager();
        let (_ctrl2, log2) = c2.get_gamma_control(mgr2);
        c2.pump(&mut display, &mut comp);
        assert_eq!(log2.lock().expect("lock").gamma_size, Some(1024));
        assert!(!log2.lock().expect("lock").failed);
    }

    #[test]
    fn hdr_active_revokes_gamma_owner_preserves_size_and_disables_crtc_ctm_and_gamma() {
        let (mut display, mut comp, out_id) = gamma_display("kylver-gamma-hdr-test");
        comp.set_output_gamma_size(out_id, 1024);

        let mut c1 = ClientHarness::connect(&mut display);
        c1.pump(&mut display, &mut comp);
        let mgr1 = c1.bind_gamma_manager();
        let (ctrl1, log1) = c1.get_gamma_control(mgr1);
        c1.pump(&mut display, &mut comp);
        let lut = GammaLut::identity(1024);
        let fd = c1.send_lut(ctrl1, "gamma-1024", &lut);
        c1.pump(&mut display, &mut comp);
        drop(fd);
        assert!(comp.outputs.get(out_id).expect("out").info.gamma_controlled);
        let _ = comp.take_pending_gamma_updates();

        // Activating HDR revokes owner, preserves gamma_size, clears gamma_controlled, and blocks new clients.
        comp.set_output_hdr_active(out_id, true);
        c1.pump(&mut display, &mut comp);
        assert!(log1.lock().expect("lock").failed);
        assert!(!comp.gamma_control.has_owner(out_id));
        assert!(!comp.outputs.get(out_id).expect("out").info.gamma_controlled);
        assert_eq!(comp.gamma_control.gamma_size_for(out_id), 1024);
        assert_eq!(
            comp.take_pending_gamma_update_for(out_id),
            Some(PendingGammaUpdate::Reset)
        );

        let plan_hdr = comp.resolve_output_color_policy(out_id, 3400, true);
        assert_eq!(plan_hdr.gamma_lut, GammaLutPolicy::Identity);
        assert_eq!(plan_hdr.ctm_matrix, ColorTransformMatrix::IDENTITY);
        assert!(plan_hdr.shader_ctm.is_some());
        assert!(plan_hdr.has_ctm_color_override);

        let mut c2 = ClientHarness::connect(&mut display);
        c2.pump(&mut display, &mut comp);
        let mgr2 = c2.bind_gamma_manager();
        let (_ctrl2, log2) = c2.get_gamma_control(mgr2);
        c2.pump(&mut display, &mut comp);
        assert!(log2.lock().expect("lock").failed);

        // Disabling output clears hdr_active while preserving gamma_size.
        let _ = comp.gamma_control.handle_output_disabled(out_id);
        assert!(!comp.gamma_control.is_output_hdr_active(out_id));
        assert_eq!(comp.gamma_control.gamma_size_for(out_id), 1024);

        // Removing output clears both hdr_active and custom gamma_size.
        comp.set_output_hdr_active(out_id, true);
        let _ = comp.gamma_control.handle_output_removed(out_id);
        assert!(!comp.gamma_control.is_output_hdr_active(out_id));
        assert_eq!(
            comp.gamma_control.gamma_size_for(out_id),
            DEFAULT_GAMMA_LUT_SIZE
        );
    }
}
